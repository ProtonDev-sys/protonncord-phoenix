//! `run` and `plugin-check`: a separate Phoenix for learning about Phoenix
//! and for checking the plugins of the catalogue one at a time.

use crate::{
    files::{self, Result},
    phoenix::{Phoenix, set_enabled},
    screen,
};
use windows::Win32::Foundation::HWND;
use std::{
    path::Path,
    thread,
    time::{Duration, Instant},
};

const STARTUP: Duration = Duration::from_secs(60);

/// `run <seconds> [plugin=<folder> ...] [NAME=value ...]`: starts Phoenix
/// with ProtonnCord, those bundled plugins and the given environment, waits,
/// and prints where its log is.
pub fn run(seconds: &str, environment: &[&str]) -> Result {
    let seconds: u64 = seconds.parse().map_err(|_| format!("not a number of seconds: {seconds}"))?;
    // `plugin=<folder>` installs that bundled plugin, approved and on.
    let (plugins, environment): (Vec<&str>, Vec<&str>) =
        environment.iter().partition(|pair| pair.starts_with("plugin="));
    let environment = pairs(&environment)?;
    files::build()?;
    let home = files::test_home("run")?;
    for plugin in plugins {
        install_approved(&home, &plugin["plugin=".len()..])?;
    }
    let phoenix = Phoenix::launch(&home, &environment)?;
    println!("Started Phoenix PID {}", phoenix.pid);
    thread::sleep(Duration::from_secs(seconds));
    println!("Log: {}", home.join("logs").join("latest.log").display());
    Ok(())
}

/// Installs the bundled plugin in `native/plugins/<folder>` into `home`,
/// approved and switched on.
pub fn install_approved(home: &Path, folder: &str) -> Result {
    let source = files::root().join("native").join("plugins").join(folder);
    let installed = crate::install::install_plugin(&source, &home.join("plugins"))?;
    protoncord_sandbox::grants::approve_manifest(&home.join("data"), &installed)?;
    set_enabled(&installed, true)
}

fn pairs<'a>(environment: &[&'a str]) -> Result<Vec<(&'a str, &'a str)>> {
    environment
        .iter()
        .map(|pair| pair.split_once('=').ok_or_else(|| format!("not NAME=value: {pair}")))
        .collect()
}

/// What a plugin's check waits for in the log once the plugin is active.
struct Check {
    /// The folder under `native/plugins`, or `<folder>:<name>` for a
    /// further check of that plugin.
    folder: &'static str,
    /// Lines the log must show, each at least once, in any order.
    lines: &'static [&'static str],
    /// Extra environment for Phoenix.
    environment: &'static [(&'static str, &'static str)],
    /// How long the lines may take: some wait on Phoenix's own timers.
    within: Duration,
    /// What to do in the window once the plugin is active, given the folder
    /// for captures: the lines may only appear after it.
    action: Option<fn(&Phoenix, &Path) -> Result>,
}

/// Every plugin of the catalogue that has a check.
const CHECKS: &[Check] = &[Check {
    folder: "no-track",
    lines: &[
        "[protonncord.no-track] active",
        "emptied the lists of a request to /science",
        // The probe reads the request Phoenix built from the description.
        "body events empty: true",
        "[tweaks] Performance metrics: installed",
        "performance metrics are no longer recorded",
    ],
    environment: &[("PROTONCORD_PROBE_TELEMETRY", "1")],
    within: Duration::from_secs(240),
    action: None,
}, Check {
    folder: "silent-typing",
    lines: &["[protonncord.silent-typing] active", "stopped a request to /channels/"],
    environment: &[],
    within: Duration::from_secs(60),
    action: Some(type_in_the_test_dm),
}, Check {
    folder: "signature",
    lines: &["[protonncord.signature] active", "a plugin changed a message before it was sent"],
    environment: &[],
    within: Duration::from_secs(60),
    action: Some(send_with_a_signature),
}, Check {
    folder: "write-upper-case",
    lines: &["[protonncord.write-upper-case] active", "a plugin changed a message before it was sent"],
    environment: &[],
    within: Duration::from_secs(60),
    action: Some(send_in_lower_case),
}, Check {
    folder: "talk-in-reverse",
    lines: &["[protonncord.talk-in-reverse] active", "a plugin changed a message before it was sent"],
    environment: &[],
    within: Duration::from_secs(60),
    action: Some(send_backwards),
}, Check {
    folder: "silent-message-toggle",
    lines: &["[protonncord.silent-message-toggle] active", "a plugin changed a message before it was sent"],
    environment: &[],
    within: Duration::from_secs(60),
    action: Some(send_silently),
}, Check {
    folder: "polish-wording",
    lines: &["[protonncord.polish-wording] active", "a plugin changed a message before it was sent"],
    environment: &[],
    within: Duration::from_secs(60),
    action: Some(send_without_apostrophes),
}, Check {
    folder: "agents",
    lines: &["[protonncord.agents] active", "ran claude: exit code 0", "protonncord.agents ran /claude", "ran grok: exit code 0"],
    environment: &[],
    within: Duration::from_secs(400),
    action: Some(ask_for_an_answer),
}, Check {
    folder: "clear-urls",
    lines: &["[protonncord.clear-urls] active", "a plugin changed a message before it was sent"],
    environment: &[],
    within: Duration::from_secs(60),
    action: Some(send_a_tracked_link),
}, Check {
    folder: "text-replace",
    lines: &["[protonncord.text-replace] active", "a plugin changed a message before it was sent"],
    environment: &[],
    within: Duration::from_secs(60),
    action: Some(send_with_a_rule),
}, Check {
    folder: "send-timestamps",
    lines: &[
        "[protonncord.send-timestamps] active",
        "a plugin changed a message before it was sent",
        "put a timestamp in the message box",
    ],
    environment: &[],
    within: Duration::from_secs(60),
    action: Some(send_a_time),
}, Check {
    folder: "no-f1",
    lines: &["[protonncord.no-f1] active", "no-f1 is on, as a plugin asked", "kept F1 from opening help", "no-f1 is off"],
    // Phoenix's shell opens are refused and logged, so help never reaches
    // the desktop's browser.
    environment: &[("PROTONCORD_PROBE_OPEN", "1")],
    within: Duration::from_secs(60),
    action: Some(press_f1),
}, Check {
    folder: "title",
    lines: &["[protonncord.title] active", "title is on, as a plugin asked", "title is off"],
    environment: &[],
    within: Duration::from_secs(60),
    action: Some(read_the_title),
}, Check {
    folder: "always-trust",
    lines: &[
        "[protonncord.always-trust] active",
        "always-trust is on, as a plugin asked",
        "trusted a link to a website without asking",
        "always-trust is off",
    ],
    // The link's shell open is refused and logged, so it never reaches the
    // desktop's browser.
    environment: &[("PROTONCORD_PROBE_OPEN", "1")],
    within: Duration::from_secs(90),
    action: Some(click_a_masked_link),
}, Check {
    folder: "no-rpc",
    lines: &[
        "[protonncord.no-rpc] active",
        "no-rpc is on, as a plugin asked",
        "kept a client out of the local RPC port",
        "kept the local RPC pipe from new clients",
        "no-rpc is off",
    ],
    environment: &[],
    within: Duration::from_secs(120),
    action: Some(talk_to_the_rpc),
}, Check {
    // Phoenix builds its client properties when it connects; the plugin
    // is on by then.
    folder: "platform-spoofer",
    lines: &[
        "[protonncord.platform-spoofer] active",
        "platform is on, as a plugin asked",
        "told Discord's servers this is Discord Android",
    ],
    environment: &[],
    within: Duration::from_secs(90),
    action: None,
}, Check {
    // The test account has unread mentions, so Phoenix badges its taskbar
    // button once it has logged in.
    folder: "no-system-badge",
    lines: &[
        "[protonncord.no-system-badge] active",
        "no-system-badge is on, as a plugin asked",
        "kept the unread badge off the taskbar",
    ],
    environment: &[],
    within: Duration::from_secs(90),
    action: None,
}, Check {
    folder: "middle-click-tweaks",
    lines: &[
        "[protonncord.middle-click-tweaks] active",
        "no-middle-click-open is on, as a plugin asked",
        "kept a middle click from opening a link",
        "no-middle-click-open is off",
    ],
    environment: &[("PROTONCORD_PROBE_OPEN", "1")],
    within: Duration::from_secs(90),
    action: Some(middle_click_a_link),
}, Check {
    folder: "client-theme",
    lines: &["[protonncord.client-theme] active", "protonncord.client-theme set its theme layer"],
    environment: &[],
    within: Duration::from_secs(60),
    action: Some(tinted_green),
}, Check {
    folder: "font-loader",
    lines: &[
        "[protonncord.font-loader] active",
        "protonncord.font-loader set its theme layer",
        "fonts: text Courier New, code Times New Roman, headings Courier New",
    ],
    environment: &[],
    within: Duration::from_secs(60),
    action: Some(capture_the_fonts),
}, Check {
    folder: "quick-theme-switcher",
    lines: &[
        "[protonncord.quick-theme-switcher] active",
        "protonncord.quick-theme-switcher chose the theme check-green",
        "protonncord.quick-theme-switcher chose Discord's colours",
    ],
    environment: &[],
    within: Duration::from_secs(60),
    action: Some(switch_themes_from_the_composer),
}, Check {
    folder: "copy-message-timestamp",
    lines: &["[protonncord.copy-message-timestamp] active", "copied <t:"],
    environment: &[],
    within: Duration::from_secs(60),
    action: Some(copy_a_timestamp),
}, Check {
    folder: "view-raw",
    lines: &["[protonncord.view-raw] active", "showing a message's raw data", "copied from the raw message"],
    environment: &[],
    within: Duration::from_secs(60),
    action: Some(view_a_raw_message),
}, Check {
    folder: "base-decoder",
    lines: &["[protonncord.base-decoder] active", "that decode to text", "copied the decoded text"],
    environment: &[],
    within: Duration::from_secs(60),
    action: Some(decode_a_message),
}, Check {
    folder: "copy-user-urls",
    lines: &["[protonncord.copy-user-urls] active", "copied a user URL"],
    environment: &[],
    within: Duration::from_secs(60),
    action: Some(copy_a_user_url),
}, Check {
    folder: "copy-user-mention",
    lines: &["[protonncord.copy-user-mention] active", "copied a user mention"],
    environment: &[],
    within: Duration::from_secs(60),
    action: Some(copy_a_user_mention),
}, Check {
    folder: "copy-channel-mention",
    lines: &["[protonncord.copy-channel-mention] active", "copied a channel mention"],
    environment: &[],
    within: Duration::from_secs(60),
    action: Some(copy_a_channel_mention),
}, Check {
    folder: "server-menu-check",
    lines: &["[protoncord.server-menu-check] active", "copied the server's ID"],
    environment: &[],
    within: Duration::from_secs(60),
    action: Some(copy_from_the_server_menu),
}, Check {
    folder: "server-info",
    lines: &["[protonncord.server-info] active", "showing a server's info", "copied a server's info"],
    environment: &[],
    within: Duration::from_secs(60),
    action: Some(show_a_servers_info),
}, Check {
    folder: "clean-channel-name",
    lines: &[
        "[protonncord.clean-channel-name] active",
        "showed a channel under a plugin's name",
        "no plugin names channels any more",
    ],
    environment: &[],
    within: Duration::from_secs(120),
    action: Some(clean_the_channel_list),
}, Check {
    folder: "permissions-viewer",
    lines: &["[protonncord.permissions-viewer] active", "showing a server's permissions", "showing a member's permissions"],
    environment: &[],
    within: Duration::from_secs(60),
    action: Some(view_permissions),
}, Check {
    folder: "implicit-relationships",
    lines: &["[protonncord.implicit-relationships] active", "people who are not friends"],
    environment: &[],
    within: Duration::from_secs(90),
    action: Some(list_who_is_not_a_friend),
}, Check {
    folder: "mutual-group-dms",
    lines: &["[protonncord.mutual-group-dms] active", "the account is in", "showed mutual group DMs on a profile"],
    environment: &[],
    within: Duration::from_secs(90),
    action: Some(show_mutual_groups),
}, Check {
    folder: "link-menu-check",
    lines: &["[protoncord.link-menu-check] active", "copied the link"],
    environment: &[],
    within: Duration::from_secs(60),
    action: Some(copy_from_a_links_menu),
}, Check {
    folder: "reverse-image-search",
    lines: &[
        "[protonncord.reverse-image-search] active",
        "searched for an image on google",
        "shell open refused: \"open\" https://lens.google.com (1 path segments, last \"uploadbyurl\")",
    ],
    // The search is reported, never opened.
    environment: &[("PROTONCORD_PROBE_OPEN", "1")],
    within: Duration::from_secs(60),
    action: Some(search_for_an_image),
}, Check {
    folder: "message-logger",
    lines: &["[protonncord.message-logger] active", "logged an edited message", "logged a deleted message"],
    environment: &[],
    within: Duration::from_secs(60),
    action: Some(edit_and_delete_a_line),
}, Check {
    // Only the account's own messages can be sent in a check: they are
    // matched, and never notified.
    folder: "keyword-notify",
    lines: &["[protonncord.keyword-notify] active", "a keyword matched one of your own messages"],
    environment: &[],
    within: Duration::from_secs(60),
    action: Some(send_a_keyword),
}, Check {
    // Nothing can be removed from the account in a check: this proves the
    // host read `READY` and the plugin listed what it watches.
    folder: "relationship-notifier",
    lines: &[
        "[protonncord.relationship-notifier] active",
        "[events] ready:",
        "[protonncord.relationship-notifier] knows",
    ],
    environment: &[],
    within: Duration::from_secs(90),
    action: Some(show_what_is_watched),
}, Check {
    // Only the account's own messages can be sent in a check, so the
    // check picks the account itself, from its own menu, and sends a line.
    folder: "message-notifier",
    lines: &["[protonncord.message-notifier] active", "MessageNotifier showed a notification"],
    environment: &[],
    within: Duration::from_secs(60),
    action: Some(notify_for_yourself),
}, Check {
    // A ping can only come from another account: this proves a sent line
    // reaches the rules, and that the account's own is left out.
    folder: "ping-notifications",
    lines: &["[protonncord.ping-notifications] active", "your own message is never notified"],
    environment: &[],
    within: Duration::from_secs(60),
    action: Some(send_an_own_ping),
}, Check {
    // A card can only come from another account's message: the account's
    // own is left out, and the page's example is drawn in the corner,
    // read there and closed with a click.
    folder: "toast-notifications",
    lines: &[
        "[protonncord.toast-notifications] active",
        "your own message never shows a card",
        "[protonncord.toast-notifications] showed a card in toast-1",
        "showed the surface \"toast-1\"",
        "drew an avatar on a card",
        "a card was closed",
    ],
    environment: &[],
    within: Duration::from_secs(90),
    action: Some(show_a_toast),
}, Check {
    // Its chord, posted to the test Phoenix over a server channel opened
    // to read, opens the palette; "first" typed into it leaves "Go to the
    // first message" on top, which Enter runs.
    folder: "command-palette",
    lines: &[
        "[protonncord.command-palette] active",
        "shortcuts watch the keys pressed in Phoenix's windows",
        "Ctrl+Shift+P was pressed; Phoenix was not given it",
        "[protonncord.command-palette] opened the palette with",
        "showed the surface \"palette\"",
        "[protonncord.command-palette] went to the first message",
        "[chat] moved the open channel to a message",
    ],
    environment: &[],
    within: Duration::from_secs(240),
    action: Some(run_from_the_command_palette),
}, Check {
    // A Luau block typed in the test DM's message box comes out indented,
    // with a suggestion picked from the list; nothing is sent.
    folder: "tab-complete",
    lines: &[
        "[protonncord.tab-complete] active",
        "text fields are read for plugins",
        "showed the surface \"suggestions\"",
    ],
    environment: &[],
    within: Duration::from_secs(240),
    action: Some(crate::code::tab_complete),
}, Check {
    // lua-language-server, found in Mason's registry from TabComplete's
    // page and installed once the host's question is allowed, completes a lua
    // block, and is removed, giving back what it was allowed.
    folder: "tab-complete:servers",
    lines: &[
        "[protonncord.tab-complete] active",
        "[protonncord.tab-complete] allowed while it ran: run:lua-language-server",
        "[protonncord.tab-complete] installed lua-language-server",
        "[protonncord.tab-complete] lua-language-server is ready",
        "showed the surface \"suggestions\"",
        "[protonncord.tab-complete] removed lua-language-server",
        "[protonncord.tab-complete] gave back: run:lua-language-server",
    ],
    environment: &[],
    within: Duration::from_secs(420),
    action: Some(crate::code::tab_complete_servers),
}, Check {
    // One server of each kind that is installed another way, each running
    // in a block of its own: from Open VSX, with npm and pip, by a batch
    // file, and one TabComplete knows itself. Needs Node.js, Python and
    // Java, and downloads some 300 MB.
    folder: "tab-complete:installs",
    lines: &["[protonncord.tab-complete] active"],
    environment: &[],
    within: Duration::from_secs(60),
    action: Some(crate::code::tab_complete_installs),
}, Check {
    // Its page's Try it shows the scare, at 5% volume, and the number on it
    // is held to its range.
    folder: "jumpscare",
    lines: &[
        "[protonncord.jumpscare] active",
        "[protonncord.jumpscare] the scare is ready",
        "showed the surface \"scare\"",
        "[protonncord.jumpscare] jumpscared",
        "ms of MP3 (44100 Hz, 2 channels) at 5%",
    ],
    environment: &[],
    within: Duration::from_secs(210),
    action: Some(show_the_jumpscare),
}, Check {
    // The mouse is posted to the test Phoenix's window, never moved.
    folder: "cursor-buddy",
    lines: &[
        "[protonncord.cursor-buddy] active",
        "[protonncord.cursor-buddy] Oneko follows the mouse",
        "[protonncord.cursor-buddy] drew the buddy over the window",
        "showed the surface \"buddy\"",
    ],
    environment: &[],
    within: Duration::from_secs(150),
    action: Some(chase_the_mouse),
}, Check {
    // Nobody can be made to join voice in a check: this proves the voice
    // changes Discord sends of others reach the plugin.
    folder: "voice-join-messages",
    lines: &["[protonncord.voice-join-messages] active", "voice changes are arriving"],
    environment: &[],
    within: Duration::from_secs(240),
    action: Some(show_the_voice_page),
}, Check {
    folder: "i-remember-you",
    lines: &["[protonncord.i-remember-you] active", "[events] ready:", "[protonncord.i-remember-you] remembers"],
    environment: &[],
    within: Duration::from_secs(90),
    action: Some(show_who_is_remembered),
}, Check {
    // Only the account's own messages can be sent in a check: a sent line
    // answers the @Protonn DM.
    folder: "ghosted",
    lines: &["[protonncord.ghosted] active", "[protonncord.ghosted] you "],
    environment: &[],
    within: Duration::from_secs(60),
    action: Some(answer_a_dm),
}, Check {
    // Pings can only come from another account: this proves the host took
    // the plugin's rule.
    folder: "silence-users",
    lines: &["[protonncord.silence-users] active", "a plugin set notification rules: 0 silenced users"],
    environment: &[],
    within: Duration::from_secs(60),
    action: Some(silence_the_test_user),
}, Check {
    // As for SilenceUsers: the host takes the rule; a DM can only ping
    // from another account.
    folder: "one-ping-per-dm",
    lines: &["[protonncord.one-ping-per-dm] active", "one ping per DM: DMs and group DMs"],
    environment: &[],
    within: Duration::from_secs(60),
    action: Some(show_the_ping_page),
}, Check {
    folder: "voice-channel-log",
    lines: &["[protonncord.voice-channel-log] active", "logging voice changes"],
    environment: &[],
    within: Duration::from_secs(240),
    action: Some(show_the_voice_log),
}, Check {
    folder: "more-commands",
    lines: &[
        "[protonncord.more-commands] active",
        "protonncord.more-commands added /lenny",
        "protonncord.more-commands ran /reverse: sending its text",
        "protonncord.more-commands ran /wordcount: a notice",
    ],
    environment: &[],
    within: Duration::from_secs(60),
    action: Some(send_more_commands),
}, Check {
    folder: "google-that",
    lines: &["[protonncord.google-that] active", "protonncord.google-that ran /googlethat: sending its text"],
    environment: &[],
    within: Duration::from_secs(60),
    action: Some(send_a_search),
}, Check {
    folder: "no-reply-mention",
    lines: &["[protonncord.no-reply-mention] active", "a reply"],
    environment: &[],
    within: Duration::from_secs(60),
    action: Some(send_a_reply),
}, Check {
    folder: "reply-ping-control",
    lines: &["[protonncord.reply-ping-control] active", "a reply to one of your messages, from you"],
    environment: &[],
    within: Duration::from_secs(60),
    action: Some(send_a_reply),
}, Check {
    folder: "repeat-messages",
    lines: &["[protonncord.repeat-messages] active", "repeated a message"],
    environment: &[],
    within: Duration::from_secs(60),
    action: Some(repeat_a_line),
}, Check {
    folder: "bypass-pin-prompt",
    lines: &["[protonncord.bypass-pin-prompt] active", "pinned a message", "unpinned a message"],
    environment: &[],
    within: Duration::from_secs(90),
    action: Some(pin_and_unpin),
}, Check {
    folder: "at-someone",
    lines: &["[protonncord.at-someone] active", "mentioned someone at random"],
    environment: &[],
    within: Duration::from_secs(60),
    action: Some(mention_someone),
}, Check {
    folder: "scheduled-messages",
    lines: &["[protonncord.scheduled-messages] active", "scheduled a message", "sent a scheduled message"],
    environment: &[],
    within: Duration::from_secs(90),
    action: Some(schedule_a_line),
}, Check {
    folder: "friend-invites",
    lines: &["[protonncord.friend-invites] active", "listed your friend invites", "created a friend invite", "revoked friend invites"],
    environment: &[],
    within: Duration::from_secs(90),
    action: Some(make_and_revoke_a_friend_invite),
}, Check {
    folder: "spotify-share-commands",
    lines: &["[protonncord.spotify-share-commands] active", "ran /track"],
    environment: &[],
    within: Duration::from_secs(60),
    action: Some(share_a_track),
}, Check {
    // Phoenix reads the last input about every ten seconds.
    folder: "custom-idle",
    lines: &[
        "[protonncord.custom-idle] active",
        "custom-idle is on, as a plugin asked",
        "Phoenix read the last input; idle after 30 minutes",
    ],
    environment: &[],
    within: Duration::from_secs(90),
    action: Some(go_idle_later),
}, Check {
    // No call is made: the check reads that the idle call end was changed
    // and changed back.
    folder: "disable-call-idle",
    lines: &[
        "[protonncord.disable-call-idle] active",
        "an idle DM call now stays, as in the camp-in-DM experiment",
        "an idle DM call ends again",
    ],
    environment: &[],
    within: Duration::from_secs(90),
    action: Some(switch_off_disable_call_idle),
}, Check {
    // No call is made: the check reads that the join was changed and
    // changed back.
    folder: "multi-voice",
    lines: &[
        "[protonncord.multi-voice] active",
        "multi-voice is on, as a plugin asked",
        "each account can be in a call at once: a join hangs up no other account",
        "a join hangs up another account's call again",
    ],
    environment: &[],
    within: Duration::from_secs(90),
    action: Some(switch_off_multi_voice),
}, Check {
    folder: "custom-commands",
    lines: &[
        "[protonncord.custom-commands] active",
        "protonncord.custom-commands added /customcheck",
        "protonncord.custom-commands ran /customcheck: sending its text",
    ],
    environment: &[],
    within: Duration::from_secs(60),
    action: Some(send_a_custom_command),
}, Check {
    folder: "message-tags",
    lines: &[
        "[protonncord.message-tags] active",
        "protonncord.message-tags ran /tags-create: a notice",
        "protonncord.message-tags added /tags-create, /tags-list, /tags-preview, /tags-delete, /tagcheck",
        "protonncord.message-tags ran /tagcheck: sending its text",
    ],
    environment: &[],
    within: Duration::from_secs(60),
    action: Some(create_and_send_a_tag),
}, Check {
    // A test fixture: a stopped request never reaches Discord.
    folder: "requests-check",
    lines: &["[protoncord.requests-check] active", "stopped a request to /channels/"],
    environment: &[],
    within: Duration::from_secs(60),
    action: Some(send_in_the_test_dm),
}, Check {
    // A test fixture: a renderer's text, small line and hiding reach chat.
    folder: "render-check",
    lines: &["[protoncord.render-check] active", "a plugin changed how a message is drawn", "a plugin hid a message"],
    environment: &[],
    within: Duration::from_secs(60),
    action: Some(draw_and_hide),
}, Check {
    folder: "normalize-message-links",
    lines: &["[protonncord.normalize-message-links] active", "a plugin changed how a message is drawn"],
    environment: &[],
    within: Duration::from_secs(60),
    action: Some(send_a_canary_link),
}, Check {
    folder: "block-keywords",
    lines: &["[protonncord.block-keywords] active", "a plugin hid a message"],
    environment: &[],
    within: Duration::from_secs(60),
    action: Some(send_a_blocked_word),
}, Check {
    folder: "unindent",
    lines: &["[protonncord.unindent] active"],
    environment: &[],
    within: Duration::from_secs(30),
    action: None,
}, Check {
    folder: "tone-indicators",
    lines: &["[protonncord.tone-indicators] active", "a plugin changed how a message is drawn"],
    environment: &[],
    within: Duration::from_secs(60),
    action: Some(send_a_tone_indicator),
}, Check {
    folder: "unit-converter",
    lines: &["[protonncord.unit-converter] active", "a plugin changed how a message is drawn"],
    environment: &[],
    within: Duration::from_secs(60),
    action: Some(send_an_amount),
}, Check {
    folder: "content-warning",
    lines: &["[protonncord.content-warning] active", "a plugin changed how a message is drawn"],
    environment: &[],
    within: Duration::from_secs(60),
    action: Some(send_a_trigger_word),
}, Check {
    folder: "gif-paste",
    lines: &[
        "[protonncord.gif-paste] active",
        "[tweaks] GIF picks: installed",
        "picked GIFs go into the message box, as a plugin asked",
        "a picked GIF's link goes into the message box",
        "picked GIFs are sent again",
    ],
    environment: &[],
    within: Duration::from_secs(60),
    action: Some(pick_a_gif),
}, Check {
    folder: "sticker-paste",
    lines: &[
        "[protonncord.sticker-paste] active",
        "[tweaks] Sticker picks: installed",
        "picked stickers go into the message box, as a plugin asked",
        "a picked sticker's link goes into the message box",
        "characters into the message box",
        "picked stickers are sent again",
    ],
    environment: &[],
    within: Duration::from_secs(60),
    action: Some(pick_a_sticker),
}, Check {
    folder: "fav-emoji-first",
    lines: &[
        "[protonncord.fav-emoji-first] active",
        "emoji autocomplete puts favourite emojis first, as a plugin asked",
        "read the account's favourites",
        "favourite emojis first in emoji autocomplete",
        "emoji autocomplete keeps Phoenix's own order again",
    ],
    environment: &[],
    within: Duration::from_secs(60),
    action: Some(type_a_favourite_emoji),
}, Check {
    folder: "save-favorite-gifs",
    lines: &["[protonncord.save-favorite-gifs] active", "favourite GIFs"],
    environment: &[],
    within: Duration::from_secs(60),
    action: Some(save_the_favourite_gifs),
}, Check {
    folder: "guild-picker-dumper",
    lines: &["[protonncord.guild-picker-dumper] active", "of a server's emojis and"],
    environment: &[],
    within: Duration::from_secs(60),
    action: Some(save_a_servers_emojis),
}, Check {
    // The test account is in servers with emojis named like "smile".
    folder: "no-server-emojis",
    lines: &[
        "[protonncord.no-server-emojis] active",
        "[tweaks] Emoji autocomplete: installed",
        "emoji autocomplete leaves server emojis out, as a plugin asked",
        "server emojis out of emoji autocomplete",
        "emoji autocomplete shows server emojis again",
    ],
    environment: &[],
    within: Duration::from_secs(60),
    action: Some(type_an_emoji_name),
}, Check {
    folder: "hide-messages",
    lines: &["[protonncord.hide-messages] active", "hid a message", "a plugin hid a message"],
    environment: &[],
    within: Duration::from_secs(60),
    action: Some(hide_a_message),
}, Check {
    folder: "reveal-all-spoilers",
    lines: &["[protonncord.reveal-all-spoilers] active", "revealed spoilers", "a plugin changed how a message is drawn"],
    environment: &[],
    within: Duration::from_secs(60),
    action: Some(reveal_a_spoiler),
}, Check {
    folder: "hide-attachments",
    lines: &["[protonncord.hide-attachments] active", "hid a message's media", "showed a message's media"],
    environment: &[],
    within: Duration::from_secs(60),
    action: Some(hide_and_show_media),
}, Check {
    folder: "unsuppress-embeds",
    lines: &[
        "[protonncord.unsuppress-embeds] active",
        "suppressed a message's embeds",
        "unsuppressed a message's embeds",
        "[chat] a plugin edited a message",
    ],
    environment: &[],
    within: Duration::from_secs(60),
    action: Some(suppress_and_unsuppress_embeds),
}, Check {
    folder: "jump-to",
    lines: &[
        "[protonncord.jump-to] active",
        "[chat] moved the open channel to a message",
        "jumped to the first message",
        "jumped to the last message",
    ],
    environment: &[],
    within: Duration::from_secs(120),
    action: Some(jump_to_first_and_last),
}, Check {
    folder: "last-active",
    lines: &["[protonncord.last-active] active", "jumped to a last message", "[chat] moved the open channel to a message"],
    environment: &[],
    within: Duration::from_secs(150),
    action: Some(jump_to_a_last_message),
}, Check {
    folder: "find-reply",
    lines: &["[protonncord.find-reply] active", "jumped to a reply", "[chat] moved the open channel to a message"],
    environment: &[],
    within: Duration::from_secs(120),
    action: Some(jump_to_a_reply),
}, Check {
    folder: "image-link",
    lines: &["[protonncord.image-link] active", "a plugin changed how a message is drawn"],
    environment: &[],
    within: Duration::from_secs(60),
    action: Some(send_an_image_link),
}, Check {
    folder: "export-messages",
    lines: &["[protonncord.export-messages] active", "exported a message"],
    environment: &[],
    within: Duration::from_secs(60),
    action: Some(export_a_message),
}, Check {
    folder: "auto-codeblock-language",
    lines: &["[protonncord.auto-codeblock-language] active", "a plugin changed how a message is drawn"],
    environment: &[],
    within: Duration::from_secs(60),
    action: Some(send_untagged_code),
}, Check {
    folder: "message-colors",
    lines: &[
        "[protonncord.message-colors] active",
        "[tweaks] Text spans: installed",
        "a plugin changed how a message is drawn",
        "drew styled spans in text",
    ],
    environment: &[],
    within: Duration::from_secs(60),
    action: Some(send_a_colour_code),
}, Check {
    folder: "url-highlighter",
    lines: &["[protonncord.url-highlighter] active", "a plugin changed how a message is drawn", "drew styled spans in text"],
    environment: &[],
    within: Duration::from_secs(60),
    action: Some(send_a_highlighted_link),
}, Check {
    folder: "show-me-your-name",
    lines: &["[protonncord.show-me-your-name] active", "a plugin decorated an author line"],
    environment: &[],
    within: Duration::from_secs(60),
    action: Some(show_usernames),
}, Check {
    folder: "custom-user-colors",
    lines: &["[protonncord.custom-user-colors] active", "a plugin decorated an author line"],
    environment: &[],
    within: Duration::from_secs(60),
    action: Some(colour_listed_users),
}, Check {
    folder: "irc-colors",
    lines: &["[protonncord.irc-colors] active", "a plugin decorated an author line"],
    environment: &[],
    within: Duration::from_secs(60),
    action: Some(colour_every_user),
}, Check {
    folder: "custom-timestamps",
    lines: &["[protonncord.custom-timestamps] active", "a plugin decorated an author line"],
    environment: &[],
    within: Duration::from_secs(60),
    action: Some(write_times_as_set),
}, Check {
    folder: "timezones",
    lines: &["[protonncord.timezones] active", "a plugin decorated an author line"],
    environment: &[],
    within: Duration::from_secs(60),
    action: Some(show_their_time),
}, Check {
    folder: "pin-icon",
    lines: &["[protonncord.pin-icon] active", "a plugin decorates message author lines"],
    environment: &[],
    within: Duration::from_secs(60),
    action: Some(pin_nothing_unpinned),
}, Check {
    // Seeded with a standard emoji: the test account may not use the husk.
    folder: "husk",
    lines: &[
        "[protonncord.husk] active",
        "[tweaks] Reactions: installed",
        "[tweaks] Chat pane: installed",
        "reacted with 💀",
        "asked Phoenix to add a reaction",
    ],
    environment: &[],
    within: Duration::from_secs(60),
    action: Some(react_from_the_menu),
}, Check {
    folder: "no-profile-themes",
    lines: &["[protonncord.no-profile-themes] active", "a plugin changed how a profile is shown"],
    environment: &[("PROTONCORD_PROBE_PROFILE", RED_THEME)],
    within: Duration::from_secs(60),
    action: Some(open_the_profile),
}, Check {
    folder: "fake-profile-themes",
    lines: &["[protonncord.fake-profile-themes] active", "a plugin changed how a profile is shown", "copied the 3y3 text"],
    environment: &[("PROTONCORD_PROBE_PROFILE", HIDDEN_RED_THEME)],
    within: Duration::from_secs(60),
    action: Some(open_a_hidden_theme),
}, Check {
    folder: "keep-current-channel",
    lines: &["[protonncord.keep-current-channel] active", "[tweaks] Navigation: installed"],
    environment: &[],
    within: Duration::from_secs(60),
    action: Some(reopen_the_test_dm),
}, Check {
    folder: "sticker-blocker",
    lines: &[
        "[protonncord.sticker-blocker] active",
        "blocked a sticker",
        "a plugin changed how a message is drawn",
        "unblocked a sticker",
    ],
    environment: &[],
    within: Duration::from_secs(90),
    action: Some(block_a_sticker),
}, Check {
    folder: "custom-rpc",
    lines: &[
        "[protonncord.custom-rpc] active",
        "a plugin changed the activities the account shows",
        "the presence sent shows 4:Custom Status, 0:Presence Check",
    ],
    environment: &[("PROTONCORD_PROBE_PRESENCE", "[]")],
    within: Duration::from_secs(60),
    action: Some(show_a_custom_activity),
}, Check {
    folder: "open-in-app",
    lines: &[
        "[protonncord.open-in-app] active",
        "open-in-app is on, as a plugin asked",
        "opened a link in its app: spotify",
        "open-in-app is off",
    ],
    environment: &[("PROTONCORD_PROBE_OPEN", "1")],
    within: Duration::from_secs(90),
    action: Some(open_a_song_in_its_app),
}, Check {
    folder: "song-link",
    lines: &["[protonncord.song-link] active", "SongLink: found the song on", "a plugin changed how a message is drawn"],
    environment: &[],
    within: Duration::from_secs(60),
    action: Some(send_a_song_link),
}, Check {
    folder: "fix-images-quality",
    lines: &[
        "[protonncord.fix-images-quality] active",
        "[tweaks] Image quality: installed",
        "image-quality is on, as a plugin asked",
        "image-quality: an embedded image of 800 by 600 is asked for whole",
    ],
    environment: &[],
    within: Duration::from_secs(90),
    action: Some(send_a_large_image),
}, Check {
    folder: "youtube-adblock",
    lines: &[
        "[protonncord.youtube-adblock] active",
        "[tweaks] YouTube ads: installed",
        "youtube-adblock is on, as a plugin asked",
        "youtube-adblock: added the ad blocker to an embed's player",
    ],
    // The script says on the player that it ran; links Phoenix would open
    // in the browser are refused and logged.
    environment: &[("PROTONCORD_PROBE_YOUTUBE", "1"), ("PROTONCORD_PROBE_OPEN", "1")],
    within: Duration::from_secs(120),
    action: Some(play_a_youtube_embed),
}, Check {
    folder: "show-roles-in-chat",
    lines: &["[protonncord.show-roles-in-chat] active", "[tweaks] Server roles: installed", "a plugin decorated an author line"],
    environment: &[],
    within: Duration::from_secs(60),
    action: Some(show_highest_roles),
}, Check {
    folder: "more-user-tags",
    lines: &[
        "[protonncord.more-user-tags] active",
        "[tweaks] Server roles: installed",
        "a plugin decorated an author line",
        "[tweaks] Member list: installed",
        "a plugin decorated a member row",
    ],
    environment: &[],
    within: Duration::from_secs(60),
    action: Some(tag_moderators),
}, Check {
    folder: "platform-indicators",
    lines: &["[protonncord.platform-indicators] active", "[tweaks] Member list: installed", "a plugin decorated a member row"],
    environment: &[],
    within: Duration::from_secs(60),
    action: Some(show_devices),
}, Check {
    folder: "show-timeout-duration",
    lines: &["[protonncord.show-timeout-duration] active", "[tweaks] Member list: installed", "a plugin decorated a member row"],
    environment: &[("PROTONCORD_PROBE_TIMEOUT", "1")],
    within: Duration::from_secs(60),
    action: Some(count_a_timeout_down),
}, Check {
    folder: "role-color-everywhere",
    lines: &["[protonncord.role-color-everywhere] active", "[tweaks] Server roles: installed", "a plugin decorates message author lines"],
    environment: &[],
    within: Duration::from_secs(60),
    action: Some(colour_as_roles),
}, Check {
    // A notification needs another account; the preview in Discord's
    // settings goes through the same volume, at 0 so nothing is heard.
    folder: "notification-volume",
    lines: &[
        "[protonncord.notification-volume] active",
        "notification-volume is on, as a plugin asked",
        "notification sounds play at 0%",
        "the notification sound preview plays at 0%",
    ],
    environment: &[],
    within: Duration::from_secs(60),
    action: Some(preview_a_notification_sound),
}, Check {
    // Nobody can be made to call in a check: this proves the host took the
    // rule, as for SilenceUsers. The account itself is listed.
    folder: "ignore-calls",
    lines: &["[protonncord.ignore-calls] active", "calls ignored from 1"],
    environment: &[],
    within: Duration::from_secs(60),
    action: Some(ignore_the_test_users_calls),
}, Check {
    folder: "copy-attachment-links",
    lines: &["[protonncord.copy-attachment-links] active", "copied an attachment's link"],
    environment: &[],
    within: Duration::from_secs(120),
    action: Some(copy_attachment_links),
}, Check {
    folder: "copy-file-contents",
    lines: &["[protonncord.copy-file-contents] active", "copied the contents of a file"],
    environment: &[],
    within: Duration::from_secs(120),
    action: Some(copy_file_contents),
}, Check {
    folder: "download-all-attachments",
    lines: &["[protonncord.download-all-attachments] active", "saved 1 of a message's attachments"],
    environment: &[],
    within: Duration::from_secs(120),
    action: Some(download_all_attachments),
}, Check {
    folder: "zip-preview",
    lines: &["[protonncord.zip-preview] active", "listed a ZIP archive of 2 entries"],
    environment: &[],
    within: Duration::from_secs(120),
    action: Some(show_zip_contents),
}, Check {
    // The test account has pending friend requests and message requests.
    folder: "no-pending-count",
    lines: &[
        "[protonncord.no-pending-count] active",
        "no-pending-count is on, as a plugin asked",
        "the DM list hides its count of",
    ],
    environment: &[],
    within: Duration::from_secs(90),
    action: Some(no_counts_beside_friends),
}, Check {
    folder: "game-activity-toggle",
    lines: &["[protonncord.game-activity-toggle] active", "a plugin changed the activities the account shows"],
    environment: &[("PROTONCORD_PROBE_PRESENCE", PROBE_GAME)],
    within: Duration::from_secs(60),
    action: Some(toggle_the_game),
}, Check {
    folder: "spotify-activity-toggle",
    lines: &["[protonncord.spotify-activity-toggle] active", "a plugin changed the activities the account shows"],
    environment: &[("PROTONCORD_PROBE_PRESENCE", PROBE_SPOTIFY)],
    within: Duration::from_secs(60),
    action: Some(toggle_spotify),
}, Check {
    folder: "rpc-editor",
    lines: &["[protonncord.rpc-editor] active", "a plugin changed the activities the account shows"],
    environment: &[("PROTONCORD_PROBE_PRESENCE", PROBE_GAME)],
    within: Duration::from_secs(60),
    action: Some(edit_the_game),
}, Check {
    folder: "rpc-stats",
    lines: &["[protonncord.rpc-stats] active", "a plugin changed the activities the account shows"],
    environment: &[("PROTONCORD_PROBE_PRESENCE", "[]")],
    within: Duration::from_secs(60),
    action: Some(count_a_sent_message),
}, Check {
    folder: "ingtoninator",
    lines: &["[protonncord.ingtoninator] active", "a plugin changed a message before it was sent"],
    environment: &[],
    within: Duration::from_secs(60),
    action: Some(send_with_ington),
}, Check {
    folder: "copy-emoji-markdown",
    lines: &["[protonncord.copy-emoji-markdown] active", "copied an emoji's markdown"],
    environment: &[],
    within: Duration::from_secs(120),
    action: Some(copy_emoji_markdown),
}, Check {
    folder: "copy-profile-colors",
    lines: &["[protonncord.copy-profile-colors] active", "copied profile colours"],
    environment: &[("PROTONCORD_PROBE_PROFILE", RED_THEME)],
    within: Duration::from_secs(60),
    action: Some(copy_profile_colours),
}, Check {
    folder: "copy-user-media-urls",
    lines: &["[protonncord.copy-user-media-urls] active", "copied the avatar URL", "copied the banner URL"],
    environment: &[("PROTONCORD_PROBE_PROFILE", PROBE_BANNER)],
    within: Duration::from_secs(60),
    action: Some(copy_user_media_urls),
}, Check {
    folder: "ignore-activities",
    lines: &[
        "[protonncord.ignore-activities] active",
        "a plugin changed the activities the account shows",
        "the activities hidden changed",
    ],
    environment: &[("PROTONCORD_PROBE_PRESENCE", PROBE_TWO)],
    within: Duration::from_secs(60),
    action: Some(ignore_an_activity),
}, Check {
    folder: "friend-codes",
    lines: &["[protonncord.friend-codes] active", "listed your friend codes"],
    environment: &[],
    within: Duration::from_secs(60),
    action: Some(make_copy_and_revoke_a_friend_code),
}, Check {
    folder: "view-icons",
    lines: &["[protonncord.view-icons] active", "showing an image: avatar", "copied an image's link"],
    environment: &[],
    within: Duration::from_secs(60),
    action: Some(view_an_avatar_and_an_icon),
}, Check {
    folder: "github-repos",
    lines: &[
        "[protonncord.github-repos] active",
        "repositories of a GitHub account",
        "showed a GitHub account's repositories",
        "a plugin changed how a profile is shown",
    ],
    environment: &[("PROTONCORD_PROBE_PROFILE", PROBE_GITHUB)],
    within: Duration::from_secs(60),
    action: Some(show_github_repositories),
}, Check {
    // A kept file for New Message is played by the preview in Discord's
    // settings; the files are silent, so nothing is heard.
    folder: "custom-sounds",
    lines: &[
        "[protonncord.custom-sounds] active",
        "[tweaks] Sound files: installed",
        "a plugin replaced the sound message1 with a wav file",
        "Phoenix plays a plugin's file",
        "a plugin replaced the sound mute with a wav file",
        "Mute plays a file of the user's now",
        "the sound message1 is Phoenix's again",
    ],
    environment: &[],
    within: Duration::from_secs(60),
    action: Some(choose_sounds),
}, Check {
    // Incoming Ring's preview in Discord's settings plays the secret
    // ringtone; nothing rings, and the sound is cut short and quiet.
    folder: "secret-ring-tone",
    lines: &[
        "[protonncord.secret-ring-tone] active",
        "a plugin has Phoenix play its sound call_ringing_beat for its sound call_ringing",
        "Phoenix plays its sound call_ringing_beat for its sound call_ringing",
    ],
    environment: &[],
    within: Duration::from_secs(60),
    action: Some(preview_the_ringtone),
}, Check {
    // A text file sent to the test DM goes under a random name.
    folder: "anonymise-file-names",
    lines: &[
        "[protonncord.anonymise-file-names] active",
        "holds 1 draft file(s) for upload hooks",
        "a draft's upload waits on this computer for the upload hooks",
        "a plugin changed a file being sent: renamed it",
        "uploaded 1 file(s) of a message as the upload hooks left them",
    ],
    environment: &[],
    within: Duration::from_secs(120),
    action: Some(send_an_anonymised_file),
}, Check {
    folder: "fix-file-extensions",
    lines: &[
        "[protonncord.fix-file-extensions] active",
        "holds 1 draft file(s) for upload hooks",
        "a plugin changed a file being sent: renamed it",
        "uploaded 1 file(s) of a message as the upload hooks left them",
    ],
    environment: &[],
    within: Duration::from_secs(120),
    action: Some(send_a_rare_extension),
}, Check {
    folder: "auto-zipper",
    lines: &[
        "[protonncord.auto-zipper] active",
        "holds 1 draft file(s) for upload hooks",
        "a plugin changed a file being sent: renamed it and replaced its",
        "uploaded 1 file(s) of a message as the upload hooks left them",
    ],
    environment: &[],
    within: Duration::from_secs(120),
    action: Some(send_a_zipped_file),
}, Check {
    folder: "no-masked-url-paste",
    lines: &[
        "[protonncord.no-masked-url-paste] active",
        "no-masked-paste is on, as a plugin asked",
        "a link pasted over a selection was pasted as it is",
    ],
    environment: &[],
    within: Duration::from_secs(90),
    action: Some(paste_a_link_over_text),
}, Check {
    folder: "split-large-messages",
    lines: &[
        "[protonncord.split-large-messages] active",
        "long-messages is on, as a plugin asked",
        "a message over the length limit goes on to the send hooks",
        "sent a long message in 2 parts",
    ],
    environment: &[],
    within: Duration::from_secs(240),
    action: Some(send_just_over_the_limit),
}, Check {
    folder: "message-compression",
    lines: &[
        "[protonncord.message-compression] active",
        "long-messages is on, as a plugin asked",
        "compressed a message of 4",
        "a message over the length limit goes on to the send hooks",
        "expanded a compressed message",
    ],
    environment: &[],
    within: Duration::from_secs(240),
    action: Some(send_a_compressed_message),
}, Check {
    folder: "invisible-chat",
    lines: &[
        "[protonncord.invisible-chat] active",
        "hid 21 characters in the message box",
        "opened a hidden message with a saved password",
    ],
    environment: &[],
    within: Duration::from_secs(120),
    action: Some(send_a_hidden_message),
}, Check {
    // A test cuts each clip to half a second at 5% at most, and the host
    // logs each one played. The boom is the MP3, so Windows' decoder ran.
    folder: "moyai",
    lines: &[
        "[protonncord.moyai] active",
        "boomed 2 times",
        "played a clip: 500 ms of ",
        "ms of MP3 (44100 Hz, 2 channels) at 5%",
    ],
    environment: &[],
    within: Duration::from_secs(60),
    action: Some(send_two_moyai),
}, Check {
    folder: "animalese",
    lines: &[
        "[protonncord.animalese] active",
        "read out 14 letters",
        "ms of WAV (44100 Hz, 1 channel) at 5%",
    ],
    environment: &[],
    within: Duration::from_secs(60),
    action: Some(send_for_animalese),
}, Check {
    // Opera GX's clips are 24-bit stereo WAV. Backspace in the empty
    // message box changes nothing, and End only moves the caret.
    folder: "keyboard-sounds",
    lines: &[
        "[protonncord.keyboard-sounds] active",
        "Opera GX key sounds are on at 100%",
        "key sounds hear the keys pressed in Phoenix's windows",
        "played a key sound for Backspace: ",
        "played a key sound for a key: ",
        "ms of WAV (44100 Hz, 2 channels) at 5%",
    ],
    environment: &[],
    within: Duration::from_secs(60),
    action: Some(press_keys_for_sounds),
}, Check {
    folder: "copy-role-mention",
    lines: &["[protonncord.copy-role-mention] active", "copied a role mention"],
    environment: &[],
    within: Duration::from_secs(150),
    action: Some(copy_a_role_mention),
}, Check {
    folder: "better-role-context",
    lines: &["[protonncord.better-role-context] active", "copied a role's colour"],
    environment: &[],
    within: Duration::from_secs(150),
    action: Some(copy_a_role_colour),
}, Check {
    folder: "in-role",
    lines: &["[protonncord.in-role] active", "members in a role"],
    environment: &[],
    within: Duration::from_secs(150),
    action: Some(list_a_roles_members),
}, Check {
    folder: "user-messages-pronouns",
    lines: &["[protonncord.user-messages-pronouns] active", "a plugin decorated an author line"],
    environment: &[("PROTONCORD_PROBE_PROFILE", PROBE_PRONOUNS)],
    within: Duration::from_secs(60),
    action: Some(show_pronouns),
}, Check {
    folder: "show-badges-in-chat",
    lines: &["[protonncord.show-badges-in-chat] active", "a plugin decorated an author line"],
    environment: &[("PROTONCORD_PROBE_PROFILE", PROBE_BADGES)],
    within: Duration::from_secs(60),
    action: Some(show_badges),
}, Check {
    folder: "friendship-ranks",
    lines: &["[protonncord.friendship-ranks] active", "a plugin changed how a profile is shown"],
    environment: &[],
    within: Duration::from_secs(60),
    action: Some(rank_the_friendship),
}, Check {
    folder: "experiments",
    lines: &["[protonncord.experiments] active", "settings lists Experiments, Build Overrides and Developer Options"],
    environment: &[],
    within: Duration::from_secs(60),
    action: Some(open_the_experiments),
}, Check {
    // PREPARE leaves it knowing one made-up session, so the devices signed
    // in now are new to it and each is notified; under a test the host only
    // logs a notification. Discord is only asked for the list.
    folder: "better-sessions",
    lines: &[
        "[protonncord.better-sessions] active",
        "[protonncord.better-sessions] learned the",
        "[protonncord.better-sessions] knows 1 device;",
    ],
    environment: &[],
    within: Duration::from_secs(120),
    action: Some(notify_of_a_sign_in),
}, Check {
    // Questify's Complete takes the place of Discord's own button on each
    // quest's tile. The check opens Quest Home and reads the tiles; nothing
    // is pressed, since Complete would accept a real quest on the account.
    folder: "questify",
    lines: &["[protonncord.questify] active", "[tweaks] Quest tile buttons: installed"],
    environment: &[],
    within: Duration::from_secs(120),
    action: Some(show_quest_home),
}, Check {
    folder: "always-expand-roles",
    lines: &["[protonncord.always-expand-roles] active", "[tweaks] Expand roles: installed", "expand-roles is on, as a plugin asked"],
    environment: &[],
    within: Duration::from_secs(60),
    action: Some(expand_the_roles),
}, Check {
    folder: "show-song-name",
    lines: &[
        "[protonncord.show-song-name] active",
        "[tweaks] Member list lines: installed",
        "probe: every member's activities are",
        "a plugin decorated a member row",
    ],
    environment: &[("PROTONCORD_PROBE_MEMBER_ACTIVITIES", PROBE_SONG)],
    within: Duration::from_secs(60),
    action: Some(name_the_song),
}, Check {
    folder: "better-activities",
    lines: &[
        "[protonncord.better-activities] active",
        "[tweaks] Member list lines: installed",
        "probe: every member's activities are",
        "a plugin decorated a member row",
    ],
    environment: &[("PROTONCORD_PROBE_MEMBER_ACTIVITIES", PROBE_ACTIVITIES)],
    within: Duration::from_secs(60),
    action: Some(list_the_activities),
}, Check {
    folder: "show-all-message-buttons",
    lines: &[
        "[protonncord.show-all-message-buttons] active",
        "show-all-message-buttons is on, as a plugin asked",
        "the hover bar shows its extra buttons without Shift",
        "show-all-message-buttons is off",
    ],
    environment: &[],
    within: Duration::from_secs(240),
    action: Some(show_every_message_button),
}, Check {
    // The plugin's own default is five.
    folder: "more-quick-reactions",
    lines: &[
        "[protonncord.more-quick-reactions] active",
        "more-quick-reactions is on, as a plugin asked",
        "the hover bar offers up to 5 quick reactions",
        "more-quick-reactions is off",
        "the hover bar offers up to 3 quick reactions",
    ],
    environment: &[],
    within: Duration::from_secs(150),
    action: Some(offer_more_quick_reactions),
}];

/// For ShowSongName's check: every member listens to a song on Spotify.
const PROBE_SONG: &str = r#"[{"type": 2, "name": "Spotify", "details": "Probe Song", "state": "Probe Artist"}]"#;
/// For BetterActivities' check: every member plays a game and watches
/// something.
const PROBE_ACTIVITIES: &str = r#"[{"type": 0, "name": "Chess"}, {"type": 3, "name": "Jazz"}]"#;

/// BetterSessions learns the devices of an account it has not checked
/// before, without a notification. With one of them alone in its storage,
/// as if the others had signed in since, it notifies of the others. The page
/// says what it may do, and nothing about the devices.
fn notify_of_a_sign_in(phoenix: &Phoenix, captures: &Path) -> Result {
    const ID: &str = "protonncord.better-sessions";
    let within = Duration::from_secs(120);
    phoenix.wait_for_log(&format!("[{ID}] learned the"), 1, within)?;
    if phoenix.log().contains("BetterSessions showed a notification") {
        return Err("the devices of the first check were notified of".into());
    }
    let plugin = installed_plugin(captures, ID)?;
    set_enabled(&plugin, false)?;
    phoenix.wait_for_log(&format!("[{ID}] unloaded"), 1, Duration::from_secs(30))?;
    let home = captures.parent().ok_or("the captures have no home")?;
    let keys = stored_keys(home, ID, "sessions")?;
    let one = keys.first().ok_or("the plugin learned no device")?;
    seed_store(home, ID, "sessions", &[(one, &[1])])?;
    set_enabled(&plugin, true)?;
    phoenix.wait_for_log(&format!("[{ID}] knows 1 device;"), 1, within)?;
    if keys.len() > 1 {
        phoenix.wait_for_log(&format!("[{ID}] notified of"), 1, within)?;
        phoenix.wait_for_log("BetterSessions showed a notification", 1, within)?;
    } else {
        println!("Only one device is signed in to the test account, so there was none to notify of.");
    }
    let window = screen::find_window(phoenix.pid).ok_or("Phoenix has no window")?;
    crate::e2e::plugin_page(phoenix, window, captures, "BetterSessions", |text| text == "Permissions", "sessions-page")?;
    Ok(())
}

/// Opens Discord's Quests page from the DM list and waits for Questify's
/// button on the quests' tiles. Only the Quests row is clicked, and the
/// page scrolled.
fn show_quest_home(phoenix: &Phoenix, captures: &Path) -> Result {
    let window = screen::find_window(phoenix.pid).ok_or("Phoenix has no window")?;
    // The Home button, then the Quests row above Direct Messages. Phoenix
    // may still be settling into its main window: the button is pressed
    // again until the DM list shows.
    let mut found = None;
    let mut read = Vec::new();
    for _ in 0..6 {
        screen::click(window, 44, 60);
        thread::sleep(Duration::from_secs(4));
        let home = screen::capture(window)?;
        let lines = screen::read_text(&home)?;
        found = lines
            .iter()
            .find(|line| crate::e2e::loose(&line.text) == "quests" && line.x < home.list_end() && line.y > 60)
            .map(screen::Line::center);
        if found.is_some() {
            break;
        }
        read = lines.iter().filter(|line| line.x < home.list_end()).map(|line| line.text.clone()).take(20).collect();
    }
    let (x, y) = found.ok_or_else(|| format!("no Quests row in the DM list, which reads {read:?}"))?;
    screen::click(window, x, y);
    // Read loosely, as `loose` reads them: "l" as "i", no spaces.
    let ours = |text: &str| {
        let text = crate::e2e::loose(text);
        [crate::e2e::loose("Complete"), crate::e2e::loose("Retry")].contains(&text)
            || text.ends_with(&crate::e2e::loose("%·Stop"))
            || text.starts_with(&crate::e2e::loose("Queued"))
    };
    // Discord's own button reads "Watch 14s" or "Watch 1m"; the line under
    // a quest's name, "Watch the video to win…", is not a button.
    let discords = |text: &str| {
        let text = crate::e2e::loose(text);
        text.strip_prefix("watch").is_some_and(|wait| {
            wait.starts_with(|c: char| c.is_ascii_digit()) && wait.chars().all(|c| c.is_ascii_digit() || "smh".contains(c))
        })
    };
    let started = Instant::now();
    let mut scrolled = 0;
    loop {
        thread::sleep(Duration::from_secs(3));
        let shown = screen::capture(window)?;
        let lines = screen::read_text(&shown)?;
        let buttons = lines.iter().filter(|line| ours(&line.text)).count();
        let watches = lines.iter().filter(|line| discords(&line.text)).count();
        if buttons > 0 {
            shown.save(&captures.join("questify-quest-home.bmp"));
            println!("questify: {buttons} tiles show Questify's button, {watches} still Discord's Watch; see questify-quest-home.bmp");
            return if watches == 0 { Ok(()) } else { Err(format!("{watches} tiles still say Watch").into()) };
        }
        if started.elapsed() > Duration::from_secs(60) {
            shown.save(&captures.join("questify-quest-home.bmp"));
            let read: Vec<&str> = lines.iter().filter(|line| line.x > shown.list_end()).map(|line| line.text.as_str()).take(40).collect();
            return Err(format!("no tile shows Questify's button; Quest Home reads {read:?}").into());
        }
        // Questify fetches the quests first; then, if the tiles are under
        // the banner, down a little at a time.
        if started.elapsed() > Duration::from_secs(30) && scrolled < 4 {
            screen::scroll(window, shown.width * 2 / 3, shown.height / 2, -2);
            scrolled += 1;
        }
    }
}

/// Experiments: User Settings lists the three staff pages, and the
/// Experiments page opens and lists Phoenix's experiments, which are named
/// by date (`2026-10-...`). Nothing on the pages is changed.
fn open_the_experiments(phoenix: &Phoenix, captures: &Path) -> Result {
    let window = screen::find_window(phoenix.pid).ok_or("Phoenix has no window")?;
    phoenix.wait_for_log("settings lists Experiments", 1, Duration::from_secs(30))?;
    let dated = |text: &str| text.contains("2025-") || text.contains("2026-") || text.contains("2027-");
    let (capture, lines) = crate::e2e::phoenix_settings_page(phoenix, window, captures, "Experiments", dated, "experiments")?;
    // The sidebar takes the left quarter; the page starts after it.
    let side = capture.width / 4;
    let squash = |text: &str| text.chars().filter(|c| c.is_alphanumeric()).collect::<String>().to_lowercase();
    for row in ["Build Overrides", "Developer Options"] {
        if !lines.iter().any(|line| line.x < side && squash(&line.text).ends_with(&squash(row))) {
            screen::press_escape(window);
            return Err(format!("the settings sidebar has no {row} row; see experiments.bmp"));
        }
    }
    let shown = lines.iter().filter(|line| line.x > side && dated(&line.text)).count();
    println!("experiments: the sidebar lists the three staff pages, and the Experiments page shows {shown} experiments");
    screen::press_escape(window);
    Ok(())
}

/// Pronouns for every profile Phoenix loads, given with
/// `PROTONCORD_PROBE_PROFILE`.
const PROBE_PRONOUNS: &str = r#"{"user_profile":{"pronouns":"probe/them"}}"#;
/// Badges for every profile Phoenix loads, given with
/// `PROTONCORD_PROBE_PROFILE`.
const PROBE_BADGES: &str = r#"{"badges":[{"id":"hypesquad_house_2","description":"HypeSquad Brilliance"},{"id":"active_developer","description":"Active Developer"}]}"#;

/// The texts the plugin logged in quotes after `prefix`.
fn quoted_after(log: &str, prefix: &str) -> Vec<String> {
    log.lines()
        .filter_map(|line| line.split_once(prefix))
        .flat_map(|(_, rest)| rest.split('"').skip(1).step_by(2).map(str::to_owned).collect::<Vec<_>>())
        .filter(|text| !text.is_empty())
        .collect()
}

/// Opens the profile of the newest author in the test DM from their name on
/// the author line, which has Phoenix load it, and closes it. Then waits
/// for the plugin to log what it shows after `prefix`, and checks one of
/// those tags is drawn on an author line.
fn tag_from_the_profile(phoenix: &Phoenix, captures: &Path, name: &str, prefix: &str) -> Result<String> {
    let window = open_the_test_dm(phoenix, captures, name)?;
    thread::sleep(Duration::from_secs(8));
    let (capture, lines) = author_lines_now(window, captures, &format!("{name}-before"))?;
    let rows = author_rows(&capture, &lines);
    let row = rows.iter().max_by_key(|row| row.pieces[0].y).ok_or("no author line is drawn in the test DM")?;
    let (left, top, right, bottom) = row.name_box();
    screen::click(window, left + ((right - left) / 2).min(20), (top + bottom) / 2);
    thread::sleep(Duration::from_secs(4));
    screen::capture(window)?.save(&captures.join(format!("{name}-profile.bmp")));
    screen::press_escape(window);
    let deadline = Instant::now() + Duration::from_secs(30);
    while quoted_after(&phoenix.log(), prefix).is_empty() && Instant::now() < deadline {
        thread::sleep(Duration::from_secs(1));
    }
    let shown = quoted_after(&phoenix.log(), prefix);
    if shown.is_empty() {
        return Err(format!("{name}: the plugin never logged \"{prefix}\"; see {name}-profile.bmp"));
    }
    // The answers are drawn a frame after they come.
    thread::sleep(Duration::from_secs(3));
    let (_, lines) = author_lines_now(window, captures, name)?;
    tag_drawn(&lines, &shown).ok_or_else(|| format!("{name}: {shown:?} were shown, but none is drawn on an author line"))
}

/// UserMessagesPronouns: the probe gives every profile pronouns; once the
/// author's profile is opened, they are drawn on the author line.
fn show_pronouns(phoenix: &Phoenix, captures: &Path) -> Result {
    let tag = tag_from_the_profile(phoenix, captures, "user-messages-pronouns", "showed an author's pronouns ")?;
    println!("user-messages-pronouns: \"{tag}\" is drawn");
    Ok(())
}

/// ShowBadgesInChat: the probe gives every profile two badges; once the
/// author's profile is opened, their short names are drawn on the author
/// line.
fn show_badges(phoenix: &Phoenix, captures: &Path) -> Result {
    let tag = tag_from_the_profile(phoenix, captures, "show-badges-in-chat", "showed an author's badges ")?;
    println!("show-badges-in-chat: \"{tag}\" is drawn");
    Ok(())
}

/// FriendshipRanks: @Protonn, a friend of the test account, has the
/// friendship's rank under the bio of their profile.
fn rank_the_friendship(phoenix: &Phoenix, captures: &Path) -> Result {
    // Friendships are known once the host has read the account's lists;
    // Phoenix loads the profile as the DM opens, so it must open after.
    phoenix.wait_for_log("[events] ready:", 1, Duration::from_secs(150))?;
    let window = open_the_test_dm(phoenix, captures, "friendship-ranks")?;
    let (capture, since) = show_the_profile(window, captures, "friendship-ranks-profile")?;
    let ranked = quoted_after(&phoenix.log(), "ranked a friendship ");
    let line = ranked.first().ok_or("the plugin ranked no friendship; is @Protonn a friend of the test account?")?;
    let title = line.trim_start_matches('*').split('*').next().unwrap_or_default().to_owned();
    let squash = |text: &str| text.chars().filter(|c| c.is_alphanumeric()).collect::<String>().to_lowercase();
    let shows = |read: &[screen::Line]| read.iter().any(|piece| squash(&piece.text).starts_with(&squash(&title)));
    // The rank is drawn small, its title bold: OCR of the whole window can
    // drop the title ("Your friendship is strong"), so the card above the
    // Since heading is read again, enlarged.
    let shown = shows(&screen::read_text(&capture)?)
        || shows(&screen::read_text_in(&capture, (since.x - 40, since.y - 500, since.x + 400, since.y), 2)?);
    if !shown {
        return Err(format!("the profile does not show the rank \"{title}\"; see friendship-ranks-profile.bmp"));
    }
    println!("friendship-ranks: the profile shows \"{line}\"");
    Ok(())
}

/// A game the probe gives Phoenix's presence, as if it were playing one.
const PROBE_GAME: &str = r#"[{"name":"Probe Game","type":0}]"#;
/// A Spotify activity the probe gives Phoenix's presence, as Discord's
/// clients send one.
const PROBE_SPOTIFY: &str = r#"[{"name":"Spotify","type":2,"flags":48,"details":"Probe Song","state":"Probe Artist","party":{"id":"spotify:probe"},"sync_id":"4uLU6hMCjMI75M1A2tKUQC"}]"#;

/// What the host logs when Discord says which activities everyone sees.
const EVERYONE_SEES: &str = "Discord shows everyone the activities ";

/// Waits for Discord to say everyone sees activities that pass `test`,
/// from the `after`th such line of the log on, and returns them.
fn everyone_sees(phoenix: &Phoenix, after: usize, test: impl Fn(&str) -> bool, what: &str) -> Result<String> {
    let deadline = Instant::now() + Duration::from_secs(60);
    loop {
        let log = phoenix.log();
        let seen: Vec<&str> =
            log.lines().filter_map(|line| line.split_once(EVERYONE_SEES).map(|(_, shown)| shown)).skip(after).collect();
        if let Some(shown) = seen.iter().find(|shown| test(shown)) {
            return Ok((*shown).to_owned());
        }
        if Instant::now() > deadline {
            return Err(format!("Discord never showed {what}; it showed {seen:?}"));
        }
        thread::sleep(Duration::from_millis(250));
    }
}

/// How many times Discord has said which activities everyone sees.
fn seen_count(phoenix: &Phoenix) -> usize {
    phoenix.log().matches(EVERYONE_SEES).count()
}

/// What the host logs of each presence it sends while the probe is on.
const SENT: &str = "the presence sent shows ";

/// Waits for a presence sent with activities that pass `test`, from the
/// `after`th sent on, and returns them. Discord's `all` session also holds
/// the sessions of test Phoenixes ended a little before, so what a check's
/// own Phoenix stopped sending is read here, not from what Discord shows.
fn presence_sent(phoenix: &Phoenix, after: usize, test: impl Fn(&str) -> bool, what: &str) -> Result<String> {
    let deadline = Instant::now() + Duration::from_secs(60);
    loop {
        let log = phoenix.log();
        let sent: Vec<&str> = log.lines().filter_map(|line| line.split_once(SENT).map(|(_, shown)| shown)).skip(after).collect();
        if let Some(shown) = sent.iter().find(|shown| test(shown)) {
            return Ok((*shown).to_owned());
        }
        if Instant::now() > deadline {
            return Err(format!("Phoenix never sent {what}; it sent {sent:?}"));
        }
        thread::sleep(Duration::from_millis(250));
    }
}

fn sent_count(phoenix: &Phoenix) -> usize {
    phoenix.log().matches(SENT).count()
}

/// Ends the probe's activities and switches the plugin off, so the last
/// presence the check's Phoenix sends, which Discord keeps for a while
/// after it is ended, has nothing of the check's: the account is left as it
/// was.
fn end_the_probe(phoenix: &Phoenix, captures: &Path, plugin: &str, added: &str) -> Result {
    let home = captures.parent().ok_or("the captures have no home")?;
    let file = home.join("probe-presence.json");
    std::fs::write(&file, "[]").map_err(|error| format!("{}: {error}", file.display()))?;
    let after = sent_count(phoenix);
    set_enabled(&installed_plugin(captures, plugin)?, false)?;
    let shown = presence_sent(phoenix, after, |shown| !shown.contains(added), "a presence without the check's activities")?;
    println!("Probe ended, plugin off: Phoenix sent {shown}");
    Ok(())
}

/// CustomRPC: Discord shows everyone the activity the plugin adds, then the
/// name typed on the plugin's page, and nothing of it once the plugin is off.
/// The test account does not share its activity, so Discord keeps the
/// activity as hidden; it reads back the same either way.
fn show_a_custom_activity(phoenix: &Phoenix, captures: &Path) -> Result {
    screen::send_to_back(screen::wait_for_window(phoenix.pid, Duration::from_secs(45))?);
    let shown = everyone_sees(phoenix, 0, |shown| shown.contains("0:Presence Check"), "the activity")?;
    println!("CustomRPC: Discord shows everyone {shown}");
    // A name typed on the plugin's page is sent and shown.
    let after = seen_count(phoenix);
    set_text_option(phoenix, captures, "CustomRPC", "Name", "Presence Readback", "custom-rpc-name")?;
    let shown = everyone_sees(phoenix, after, |shown| shown.contains("0:Presence Readback"), "the new name")?;
    println!("CustomRPC: after the name changed, Discord shows everyone {shown}");
    if shown.contains("Presence Check") {
        return Err("Discord still shows the old name beside the new one".into());
    }
    // The presence goes again without the activity once the plugin stops,
    // and Discord shows the account as it was.
    let after = seen_count(phoenix);
    set_enabled(&installed_plugin(captures, "protonncord.custom-rpc")?, false)?;
    let shown = everyone_sees(phoenix, after, |shown| !shown.contains("Presence"), "the activity gone")?;
    println!("CustomRPC off: Discord shows everyone {shown}");
    Ok(())
}

/// The share of red around a point: a composer button in its danger state.
fn red_around(capture: &screen::Capture, x: i32, y: i32) -> f64 {
    let mut red = 0;
    let mut all = 0;
    for py in y - 10..=y + 10 {
        for px in x - 10..=x + 10 {
            let [r, g, b] = capture.pixel(px, py);
            all += 1;
            red += i32::from(r > g.saturating_add(60) && r > b.saturating_add(40));
        }
    }
    f64::from(red) / f64::from(all)
}

/// Clicks the plugin's composer button, the last in the @Protonn
/// conversation's row, and returns the capture after it and the button's
/// middle.
fn click_the_composer_button(window: HWND, captures: &Path, name: &str) -> Result<(screen::Capture, (i32, i32))> {
    let before = screen::capture(window)?;
    let (field, x) = crate::live::lock(&before)?;
    let y = field.center().1;
    screen::click(window, x, y);
    thread::sleep(Duration::from_secs(2));
    let after = screen::capture(window)?;
    after.save(&captures.join(format!("{name}.bmp")));
    Ok((after, (x, y)))
}

/// A toggle plugin: Discord shows the probe's `activity`; Phoenix stops
/// sending it once the composer button is clicked, when the button is red,
/// and sends it again once it is clicked again. The account is left
/// showing what it did.
fn toggle_an_activity(phoenix: &Phoenix, captures: &Path, name: &str, plugin: &str, activity: &str) -> Result {
    let window = open_the_test_dm(phoenix, captures, name)?;
    let shown = everyone_sees(phoenix, 0, |shown| shown.contains(activity), "the probe's activity")?;
    println!("{name}: Discord shows everyone {shown}");
    let after = sent_count(phoenix);
    let (off, (x, y)) = click_the_composer_button(window, captures, &format!("{name}-off"))?;
    if red_around(&off, x, y) < 0.05 {
        return Err(format!("the button is not red once sharing is off; see {name}-off.bmp"));
    }
    let shown = presence_sent(phoenix, after, |shown| !shown.contains(activity), "the activity hidden")?;
    println!("{name} off: Phoenix sent {shown}");
    let after = sent_count(phoenix);
    let (on, _) = click_the_composer_button(window, captures, &format!("{name}-on"))?;
    if red_around(&on, x, y) > 0.05 {
        return Err(format!("the button stays red once sharing is on; see {name}-on.bmp"));
    }
    let shown = presence_sent(phoenix, after, |shown| shown.contains(activity), "the activity back")?;
    println!("{name} on again: Phoenix sent {shown}");
    end_the_probe(phoenix, captures, plugin, activity)
}

/// GameActivityToggle hides the probe's game and shows it again.
fn toggle_the_game(phoenix: &Phoenix, captures: &Path) -> Result {
    toggle_an_activity(phoenix, captures, "game", "protonncord.game-activity-toggle", "0:Probe Game")
}

/// SpotifyActivityToggle hides the probe's Spotify activity and shows it
/// again.
fn toggle_spotify(phoenix: &Phoenix, captures: &Path) -> Result {
    toggle_an_activity(phoenix, captures, "spotify", "protonncord.spotify-activity-toggle", "2:Spotify")
}

/// RpcEditor: Discord shows the probe's game as the edits file that
/// `PREPARE` wrote says, which the plugin takes over; then under the name
/// typed on the plugin's page; and with the game's switch there off, Phoenix
/// sends the game as it was.
fn edit_the_game(phoenix: &Phoenix, captures: &Path) -> Result {
    let window = screen::wait_for_window(phoenix.pid, Duration::from_secs(45))?;
    screen::send_to_back(window);
    let shown = everyone_sees(phoenix, 0, |shown| shown.contains("2:Edited Game (Edited Probe Game)"), "the edited game")?;
    println!("RpcEditor: Discord shows everyone {shown}");
    let window = screen::find_window(phoenix.pid).ok_or("Phoenix has no window")?;
    crate::e2e::plugin_page(phoenix, window, captures, "RpcEditor", |shown| shown == "Probe Game", "rpc-editor-page")?;
    // The game's row folds open on its edit.
    let ui = crate::e2e::Ui { window, captures: captures.to_path_buf(), phoenix };
    ui.press("Probe Game", "rpc-editor-row")?;
    let (seen, sent) = (seen_count(phoenix), sent_count(phoenix));
    ui.type_beside("Name", "Edited Again", "rpc-editor-name")?;
    let shown = presence_sent(
        phoenix,
        sent,
        |shown| shown.contains("2:Edited Again") && !shown.contains("0:Probe Game") && !shown.contains("Edited Game"),
        "the name typed, alone",
    )?;
    println!("RpcEditor, a name typed: Phoenix sent {shown}");
    let shown = everyone_sees(phoenix, seen, |shown| shown.contains("2:Edited Again"), "the name typed")?;
    println!("RpcEditor, a name typed: Discord shows everyone {shown}");
    let sent = sent_count(phoenix);
    ui.toggle("Probe Game", "rpc-editor-off")?;
    let shown =
        presence_sent(phoenix, sent, |shown| shown.contains("0:Probe Game") && !shown.contains("Edited"), "the game unedited")?;
    println!("RpcEditor, edit switched off: Phoenix sent {shown}");
    end_the_probe(phoenix, captures, "protonncord.rpc-editor", "Probe Game")
}

/// RpcStats: Discord shows the activity counting today's messages, and
/// counts one more once a line is sent in the @Protonn DM.
fn count_a_sent_message(phoenix: &Phoenix, captures: &Path) -> Result {
    const COUNT: &str = "0:RPCStats (Messages sent today: ";
    let count = |shown: &str| -> Option<u64> {
        shown.split_once(COUNT)?.1.split(')').next()?.parse().ok()
    };
    screen::send_to_back(screen::wait_for_window(phoenix.pid, Duration::from_secs(45))?);
    let shown = everyone_sees(phoenix, 0, |shown| count(shown).is_some(), "the count")?;
    let before = count(&shown).unwrap_or_default();
    println!("RpcStats: Discord shows everyone {shown}");
    let after = seen_count(phoenix);
    let (line, lines) = send_a_line(phoenix, captures, "rpc-stats", "rpc stats check")?;
    stamped_line(&lines, &line)?;
    let shown = everyone_sees(phoenix, after, |shown| count(shown).is_some_and(|now| now > before), "a higher count")?;
    println!("RpcStats, a line sent: Discord shows everyone {shown}");
    // Off, Phoenix sends the presence without it.
    end_the_probe(phoenix, captures, "protonncord.rpc-stats", "RPCStats")
}

/// Ingtoninator: a sent word gets "ington", and once the composer button
/// turns it off, the next line goes as typed.
fn send_with_ington(phoenix: &Phoenix, captures: &Path) -> Result {
    // The only word that may take it: the stamp after it is not a word.
    let (line, lines) = send_a_line(phoenix, captures, "ington", "plumcheck")?;
    let shown = stamped_line(&lines, &line)?;
    if !ington_read(&shown).contains("plumcheckington") {
        return Err(format!("the sent line reads \"{shown}\", without -ington"));
    }
    let window = screen::find_window(phoenix.pid).ok_or("Phoenix has no window")?;
    let before = screen::capture(window)?;
    let (field, _) = crate::live::lock(&before)?;
    click_the_composer_button(window, captures, "ington-off")?;
    // The click moved the focus to the button.
    screen::click(window, field.center().0, field.center().1);
    thread::sleep(Duration::from_secs(1));
    let (line, lines) = send_another(window, captures, "ington-off", "plumcheck")?;
    let shown = stamped_line(&lines, &line)?;
    if ington_read(&shown).contains("ington") {
        return Err(format!("the line sent with the button off reads \"{shown}\""));
    }
    Ok(())
}

/// A sent line as Ingtoninator's check compares it: the small "i" of
/// "ington", which OCR may read as an "l" or "I", taken as read.
fn ington_read(shown: &str) -> String {
    shown.replace("lngton", "ington").replace("Ington", "ington")
}

/// Types a word, selects it, pastes a link over it and sends it: the link
/// goes as it is, not as `[word](link)`.
fn paste_a_link_over_text(phoenix: &Phoenix, captures: &Path) -> Result {
    const VK_A: usize = 0x41;
    const VK_V: usize = 0x56;
    let window = open_the_test_dm(phoenix, captures, "paste")?;
    let stamp = stamp().to_string();
    let link = format!("https://example.com/maskcheck/{stamp}");
    let _saved = crate::clipboard::Saved::take();
    if !crate::clipboard::set_text(&link) {
        return Err("the clipboard is busy".into());
    }
    screen::type_text(window, "linktext");
    thread::sleep(Duration::from_secs(1));
    screen::press_with_control(phoenix.pid, window, VK_A, 0x1e)?;
    screen::press_with_control(phoenix.pid, window, VK_V, 0x2f)?;
    thread::sleep(Duration::from_secs(1));
    let capture = screen::capture(window)?;
    capture.save(&captures.join("paste-typed.bmp"));
    screen::press_enter(window);
    thread::sleep(Duration::from_secs(12));
    let capture = screen::capture(window)?;
    capture.save(&captures.join("paste-sent.bmp"));
    let lines = screen::read_text(&capture)?;
    let shown = stamped_line(&lines, &stamp)?;
    if !shown.contains("maskcheck") || shown.contains("linktext") {
        return Err(format!("the sent line reads \"{shown}\", not the link alone"));
    }
    Ok(())
}

/// The test account's limit on a message: it has Nitro.
const ACCOUNT_LIMIT: usize = 4000;

/// Sends a message one character over the account's limit, ending in a
/// word of its own: it arrives as two messages, the second that word.
fn send_just_over_the_limit(phoenix: &Phoenix, captures: &Path) -> Result {
    let window = open_the_test_dm(phoenix, captures, "split")?;
    let stamp = stamp();
    let (head, tail) = (format!("splitcheck {stamp} "), format!(" tail{stamp}"));
    let mut filler = "word ".repeat(ACCOUNT_LIMIT / 5);
    filler.truncate(ACCOUNT_LIMIT + 1 - head.len() - tail.len());
    let text = format!("{head}{filler}{tail}");
    if text.chars().count() != ACCOUNT_LIMIT + 1 {
        return Err(format!("made a message of {} characters, not {}", text.chars().count(), ACCOUNT_LIMIT + 1));
    }
    screen::type_text(window, &text);
    thread::sleep(Duration::from_secs(2));
    screen::capture(window)?.save(&captures.join("split-typed.bmp"));
    screen::press_enter(window);
    // The second part goes a second after the first; then it has to arrive.
    let sent = phoenix.wait_for_log("long message in", 1, Duration::from_secs(60));
    thread::sleep(Duration::from_secs(8));
    let capture = screen::capture(window)?;
    capture.save(&captures.join("split-sent.bmp"));
    sent?;
    let lines = screen::read_text(&capture)?;
    if lines.iter().any(|line| line.text.contains("could not be delivered")) {
        return Err("Phoenix says a part could not be delivered".into());
    }
    let last = lines
        .iter()
        .filter(|line| line.text.contains(&format!("tail{stamp}")) || line.text.contains(&format!("tai1{stamp}")))
        .max_by_key(|line| line.y)
        .ok_or("the second part is not shown")?;
    println!("split: the second part reads \"{}\"", last.text);
    Ok(())
}

/// Sends a long message that compresses well: Discord gets it compressed,
/// and chat draws what Discord sent back expanded.
fn send_a_compressed_message(phoenix: &Phoenix, captures: &Path) -> Result {
    let window = open_the_test_dm(phoenix, captures, "compress")?;
    let stamp = stamp();
    let mut text = format!("compresscheck {stamp}");
    while text.chars().count() <= ACCOUNT_LIMIT + 100 {
        text.push_str(" the same few words again");
    }
    screen::type_text(window, &text);
    thread::sleep(Duration::from_secs(2));
    screen::press_enter(window);
    thread::sleep(Duration::from_secs(15));
    let capture = screen::capture(window)?;
    capture.save(&captures.join("compress-sent.bmp"));
    let lines = screen::read_text(&capture)?;
    if lines.iter().any(|line| line.text.contains("could not be delivered")) {
        return Err("Phoenix says the message could not be delivered".into());
    }
    let shown = stamped_line(&lines, &format!("compresscheck {stamp}"))?;
    if !shown.contains("compresscheck") {
        return Err(format!("the sent message reads \"{shown}\", not expanded"));
    }
    Ok(())
}

/// Hides a secret in a cover line with the composer button and sends it:
/// chat draws the cover with the secret opened under it.
fn send_a_hidden_message(phoenix: &Phoenix, captures: &Path) -> Result {
    let window = open_the_test_dm(phoenix, captures, "hidden")?;
    let stamp = stamp();
    let (secret, cover) = (format!("secretcheck{stamp}"), format!("cover check {stamp}"));
    click_the_composer_button(window, captures, "hidden-button")?;
    for (title, text, button, name) in [
        ("Hidden message", secret.as_str(), "Next", "hidden-secret"),
        ("Message everyone sees, two words or more", cover.as_str(), "Hide", "hidden-cover"),
    ] {
        let (dialog, _) = plugin_window(phoenix, captures, title, name)?;
        edit_in_plugin_window(phoenix, dialog, text)?;
        window_and_all(dialog)?.save(&captures.join(format!("{name}-typed.bmp")));
        if button == "Next" {
            press(phoenix, dialog, title, button)?;
        } else {
            // Enter accepts a line of text, as its button does.
            ended(phoenix, dialog, title, "Enter", || screen::press_enter(dialog))?;
        }
    }
    thread::sleep(Duration::from_secs(3));
    let capture = screen::capture(window)?;
    capture.save(&captures.join("hidden-typed.bmp"));
    screen::press_enter(window);
    thread::sleep(Duration::from_secs(12));
    let capture = screen::capture(window)?;
    capture.save(&captures.join("hidden-sent.bmp"));
    let lines = screen::read_text(&capture)?;
    stamped_line(&lines, &cover)?;
    let under = below(&lines, &format!("check {stamp}"))?;
    // The secret is drawn small, and OCR can read a digit of its stamp as
    // a letter ("1796S37672"); the word before it must read as it is.
    let opened = |text: &str| {
        text.split_once("secretcheck")
            .is_some_and(|(_, rest)| as_digits(rest).starts_with(&stamp.to_string()))
    };
    if !under.iter().take(3).any(|line| opened(&line.text)) {
        let read: Vec<&str> = under.iter().take(3).map(|line| line.text.as_str()).collect();
        return Err(format!("the secret is not drawn under the cover: below it reads {read:?}"));
    }
    Ok(())
}

/// Moyai: a line with two 🗿 sent in the @Protonn DM booms twice.
fn send_two_moyai(phoenix: &Phoenix, captures: &Path) -> Result {
    let (line, lines) = send_a_line(phoenix, captures, "moyai", "moyai check 🗿🗿")?;
    stamped_line(&lines, &line)?;
    phoenix.wait_for_log("boomed 2 times", 1, Duration::from_secs(30))
}

/// Animalese: a short line sent in the @Protonn DM is read out, a clip a
/// letter: "animalese check" has 14 sounds, its repeated letters once.
fn send_for_animalese(phoenix: &Phoenix, captures: &Path) -> Result {
    let (line, lines) = send_a_line(phoenix, captures, "animalese", "animalese check")?;
    stamped_line(&lines, &line)?;
    phoenix.wait_for_log("read out 14 letters", 1, Duration::from_secs(30))
}

/// KeyboardSounds: Backspace and End pressed in the @Protonn DM's empty
/// message box each play a key sound.
fn press_keys_for_sounds(phoenix: &Phoenix, captures: &Path) -> Result {
    const VK_END: usize = 0x23;
    let window = open_the_test_dm(phoenix, captures, "keys")?;
    phoenix.wait_for_log("key sounds are on", 1, Duration::from_secs(30))?;
    screen::press_backspace(window, 1);
    thread::sleep(Duration::from_millis(800));
    screen::press_key(window, VK_END, 0x4f | (1 << 8));
    phoenix.wait_for_log("played a key sound for a key: ", 1, Duration::from_secs(15))?;
    screen::capture(window)?.save(&captures.join("keys-pressed.bmp"));
    Ok(())
}

/// Sends a line and hovers it with the plugin on, with it off, and with it
/// off and Shift held: with the plugin on the bar must be the one Shift
/// shows, and without either it must be smaller. Then switches the plugin
/// on again and clicks Delete on the line's bar: Phoenix must still ask,
/// and the line goes once the question's Delete is clicked.
fn show_every_message_button(phoenix: &Phoenix, captures: &Path) -> Result {
    let sent = send_to_hover(phoenix, captures, "buttons", "hover bar check")?;
    let on = sent.hover(captures, "buttons-on")?;
    switch_off(phoenix, captures, "protonncord.show-all-message-buttons", "show-all-message-buttons is off")?;
    let off = sent.hover(captures, "buttons-off")?;
    screen::hold_shift(phoenix.pid, sent.window, true)?;
    let shift = sent.hover(captures, "buttons-shift");
    screen::hold_shift(phoenix.pid, sent.window, false)?;
    let shift = shift?;
    let bar = sent.bar(&on);
    let (on_shift, on_off) = (crate::live::changed(&on, &shift, bar), crate::live::changed(&on, &off, bar));
    println!("buttons: the bar with the plugin on differs from Shift's by {on_shift:.4}, from without either by {on_off:.4}");
    if on_off < 0.002 {
        return Err("the hover bar is the same with the plugin on and off; see buttons-on.bmp and buttons-off.bmp".into());
    }
    if on_shift > on_off / 4.0 {
        return Err("the hover bar with the plugin on is not the one Shift shows; see buttons-on.bmp and buttons-shift.bmp".into());
    }
    set_enabled(&installed_plugin(captures, "protonncord.show-all-message-buttons")?, true)?;
    phoenix.wait_for_log("show-all-message-buttons is on, as a plugin asked", 2, Duration::from_secs(30))?;
    delete_asks_first(&sent, captures)
}

/// Clicks the Delete button of the check's fresh line's bar, with Shift's
/// buttons shown by the plugin: the line may go only after Phoenix asks.
fn delete_asks_first(sent: &Hoverable, captures: &Path) -> Result {
    // Other lines may have come in since; find the row again.
    let lines = screen::read_text(&screen::capture(sent.window)?)?;
    let row = lines.iter().filter(|shown| shown.text.contains(&sent.stamp)).max_by_key(|shown| shown.y);
    let (_, y) = row.ok_or("the check's line is no longer shown")?.center();
    let sent = &Hoverable { window: sent.window, x: sent.x, y, stamp: sent.stamp.clone() };
    let hovered = sent.hover(captures, "delete-hovered")?;
    // Delete is the bar's last button, its bin drawn in red.
    let (left, top, right, _) = sent.bar(&hovered);
    let red = |x: i32, y: i32| {
        let [r, g, b] = hovered.pixel(x, y);
        r >= 180 && r >= g.saturating_add(80) && r >= b.saturating_add(80)
    };
    let reds: Vec<(i32, i32)> =
        (top..sent.y).flat_map(|y| (left..right).map(move |x| (x, y))).filter(|&(x, y)| red(x, y)).collect();
    let rightmost = reds.iter().map(|&(x, _)| x).max().ok_or("the hover bar has no red Delete button; see delete-hovered.bmp")?;
    let bin: Vec<&(i32, i32)> = reds.iter().filter(|(x, _)| *x >= rightmost - 24).collect();
    if bin.len() < 20 {
        return Err("the hover bar's Delete button is not found; see delete-hovered.bmp".into());
    }
    let x = bin.iter().map(|(x, _)| x).sum::<i32>() / bin.len() as i32;
    let y = bin.iter().map(|(_, y)| y).sum::<i32>() / bin.len() as i32;
    screen::click(sent.window, x, y);
    thread::sleep(Duration::from_secs(2));
    let asking = screen::capture(sent.window)?;
    asking.save(&captures.join("delete-asking.bmp"));
    let lines = screen::read_text(&asking)?;
    let Some(title) = lines.iter().find(|shown| shown.text.contains("Delete Message")) else {
        let shown = lines.iter().any(|shown| shown.text.contains(&sent.stamp));
        screen::press_escape(sent.window);
        return Err(if shown {
            "clicking the bar's Delete opened nothing; see delete-asking.bmp".into()
        } else {
            "the bar's Delete deleted the line without asking; see delete-hovered.bmp and delete-asking.bmp".into()
        });
    };
    // The question's own Delete, under the message it shows.
    let button = lines.iter().filter(|shown| shown.text.trim() == "Delete" && shown.y > title.y).min_by_key(|shown| shown.y);
    let Some(button) = button else {
        screen::press_escape(sent.window);
        return Err("Phoenix's question has no Delete button; see delete-asking.bmp".into());
    };
    // Only the check's own line is deleted: the question shows the message.
    if !lines.iter().any(|shown| shown.text.contains(&sent.stamp) && shown.y > title.y && shown.y < button.y) {
        screen::press_escape(sent.window);
        return Err("Phoenix asks about another message than the check's line; see delete-asking.bmp".into());
    }
    let (x, y) = button.center();
    screen::click(sent.window, x, y);
    thread::sleep(Duration::from_secs(3));
    let after = screen::capture(sent.window)?;
    after.save(&captures.join("delete-deleted.bmp"));
    if screen::read_text(&after)?.iter().any(|shown| shown.text.contains(&sent.stamp)) {
        return Err("the line is still there after its deletion was confirmed; see delete-deleted.bmp".into());
    }
    println!("delete: Phoenix asked \"Delete Message\" before deleting the line, with the plugin on");
    Ok(())
}

/// A line sent in the @Protonn DM, where its row is to be hovered.
struct Hoverable {
    window: HWND,
    x: i32,
    y: i32,
    /// The line's stamp.
    stamp: String,
}

impl Hoverable {
    /// Hovers the row and captures the window as `name.bmp`.
    fn hover(&self, captures: &Path, name: &str) -> Result<screen::Capture> {
        // Away first, so the bar is drawn afresh.
        screen::hover(self.window, self.x, 60);
        thread::sleep(Duration::from_millis(700));
        screen::hover(self.window, self.x, self.y);
        thread::sleep(Duration::from_millis(1200));
        let capture = screen::capture(self.window)?;
        capture.save(&captures.join(format!("{name}.bmp")));
        Ok(capture)
    }

    /// Where the hover bar sits: over the top right of the hovered row.
    fn bar(&self, capture: &screen::Capture) -> (i32, i32, i32, i32) {
        (capture.width / 3, (self.y - 70).max(0), capture.width - 8, (self.y + 20).min(capture.height))
    }
}

/// Sends `text` with a stamp in the @Protonn DM and finds its row.
fn send_to_hover(phoenix: &Phoenix, captures: &Path, name: &str, text: &str) -> Result<Hoverable> {
    let (line, _) = send_a_line(phoenix, captures, name, text)?;
    let window = screen::find_window(phoenix.pid).ok_or("Phoenix's window is gone")?;
    let (_, lines) = at_present(window, captures, &format!("{name}-present"))?;
    let stamp = line.rsplit(' ').next().unwrap_or_default();
    let sent = lines
        .iter()
        .filter(|shown| shown.text.contains(stamp))
        .max_by_key(|shown| shown.y)
        .ok_or_else(|| format!("\"{line}\" is not shown as sent"))?;
    let (x, y) = sent.center();
    Ok(Hoverable { window, x, y, stamp: stamp.to_owned() })
}

/// Sends a line and hovers it with the plugin on and off: with it on, the
/// bar must be wider, offering more quick reactions. Phoenix makes the
/// list as a conversation opens (on 2498 only then), so the conversation is
/// opened again once the plugin is off.
fn offer_more_quick_reactions(phoenix: &Phoenix, captures: &Path) -> Result {
    let sent = send_to_hover(phoenix, captures, "reactions", "quick reactions check")?;
    let on = sent.hover(captures, "reactions-on")?;
    switch_off(phoenix, captures, "protonncord.more-quick-reactions", "more-quick-reactions is off")?;
    let window = open_the_test_dm(phoenix, captures, "reactions-again")?;
    let (_, lines) = at_present(window, captures, "reactions-again-present")?;
    let row = lines
        .iter()
        .filter(|shown| shown.text.contains(&sent.stamp))
        .max_by_key(|shown| shown.y)
        .ok_or("the check's line is not shown once the conversation is opened again; see reactions-again-present.bmp")?;
    let (x, y) = row.center();
    // The two bars are compared where they are drawn, over the same row.
    if (y - sent.y).abs() > 4 {
        return Err(format!("the check's line moved from y {} to {y} when the conversation was opened again", sent.y));
    }
    let again = Hoverable { window, x, y: sent.y, stamp: sent.stamp.clone() };
    let mut on_off = 0.0;
    for _ in 0..3 {
        let off = again.hover(captures, "reactions-off")?;
        on_off = crate::live::changed(&on, &off, sent.bar(&on));
        if on_off >= 0.002 {
            break;
        }
        thread::sleep(Duration::from_secs(2));
    }
    println!("reactions: the bar with the plugin on differs from the one without by {on_off:.4}");
    if on_off < 0.002 {
        return Err("the hover bar is the same with the plugin on and off; see reactions-on.bmp and reactions-off.bmp".into());
    }
    Ok(())
}

/// A plugin's options as saved: each option's ID and value.
type Values = &'static [(&'static str, &'static [u8])];

/// Options a check's plugin starts with, saved in its storage before
/// Phoenix starts: the folder, the plugin's ID, and the values.
const SEEDS: &[(&str, &str, Values)] = &[
    ("signature", "protonncord.signature", &[("name", b"a chronic discord user")]),
    // Sent links are left as typed, so the shown one is the renderer's.
    ("normalize-message-links", "protonncord.normalize-message-links", &[("sent", &[0])]),
    // As earlier versions of these three saved them, so what they take over
    // is checked too.
    ("block-keywords", "protonncord.block-keywords", &[("words", b"blockedcheck")]),
    // Pale and opaque, so OCR still reads the blue link over it.
    ("url-highlighter", "protonncord.url-highlighter", &[("patterns", b"*example.com/spancheck*"), ("colour", b"#ffe680ff")]),
    ("content-warning", "protonncord.content-warning", &[("words", b"warningcheck")]),
    // To imperial units, whatever this PC's region uses.
    ("unit-converter", "protonncord.unit-converter", &[("metric", b"Imperial")]),
    ("client-theme", "protonncord.client-theme", &[("colour", b"#1f2b22")]),
    ("font-loader", "protonncord.font-loader", &[("text", b"Courier New"), ("code", b"Times New Roman")]),
    ("custom-user-colors", "protonncord.custom-user-colors", &[("colors", b"Protonn=#ff0000")]),
    ("custom-timestamps", "protonncord.custom-timestamps", &[("format", b"YYYY/MM/DD HH:mm:ss")]),
    ("timezones", "protonncord.timezones", &[("zones", b"Protonn=UTC+5:30")]),
    (
        "custom-commands",
        "protonncord.custom-commands",
        // A table's row: its cells end with \x1f.
        &[("commands", b"customcheck\x1fcustom check {stamp}\x1fSends the custom check")],
    ),
    ("husk", "protonncord.husk", &[("emoji", "💀".as_bytes())]),
    (
        "custom-rpc",
        "protonncord.custom-rpc",
        &[("name", b"Presence Check"), ("details", b"Checking activities"), ("type", b"Playing")],
    ),
    // Bots' roles too, so a channel where bots post has roles to show.
    ("show-roles-in-chat", "protonncord.show-roles-in-chat", &[("bots", &[1])]),
    // The test account has Nitro, so its limit is 4000 characters.
    ("split-large-messages", "protonncord.split-large-messages", &[("nitro", &[1])]),
    ("message-compression", "protonncord.message-compression", &[("nitro", &[1])]),
    // Silent, so a check plays nothing out loud.
    ("notification-volume", "protonncord.notification-volume", &[("volume", b"0")]),
    // Long enough for the check to read the card before it closes.
    ("toast-notifications", "protonncord.toast-notifications", &[("seconds", b"30")]),
    // Quiet, so a check plays the scare's song softly.
    ("jumpscare", "protonncord.jumpscare", &[("volume", b"5")]),
    ("ignore-activities", "protonncord.ignore-activities", &[("names", b"Probe Game")]),
    // Words, which the OCR reads, in place of symbols.
    ("platform-indicators", "protonncord.platform-indicators", &[("words", &[1])]),
];

/// Saves the options `SEEDS` gives for `folder` in the plugin's storage
/// under `home`, in the host's storage format.
fn seed_options(folder: &str, home: &Path) -> Result {
    let Some((_, id, values)) = SEEDS.iter().find(|(name, ..)| *name == folder) else { return Ok(()) };
    seed_store(home, id, "options", values)
}

/// Saves `values` in the `namespace` of the storage of the plugin `id`
/// under `home`, in the host's storage format.
fn seed_store(home: &Path, id: &str, namespace: &str, values: &[(&str, &[u8])]) -> Result {
    let mut values: Vec<_> = values.to_vec();
    values.sort_unstable();
    let mut bytes = Vec::new();
    bytes.extend_from_slice(b"PCKV");
    bytes.extend_from_slice(&1u32.to_le_bytes());
    bytes.extend_from_slice(&(values.len() as u32).to_le_bytes());
    bytes.extend_from_slice(&0u32.to_le_bytes());
    for (key, value) in &values {
        bytes.extend_from_slice(&(key.len() as u32).to_le_bytes());
        bytes.extend_from_slice(&(value.len() as u32).to_le_bytes());
        bytes.extend_from_slice(key.as_bytes());
        bytes.extend_from_slice(value);
    }
    let checksum = crc32(&[&bytes[4..12], &bytes[16..]]);
    bytes[12..16].copy_from_slice(&checksum.to_le_bytes());
    let folder = home.join("data").join(id).join("storage");
    std::fs::create_dir_all(&folder).map_err(|error| format!("{}: {error}", folder.display()))?;
    let file = folder.join(format!("ns-{namespace}.kv"));
    std::fs::write(&file, bytes).map_err(|error| format!("{}: {error}", file.display()))
}

/// The keys in the `namespace` of the storage of the plugin `id` under
/// `home`.
fn stored_keys(home: &Path, id: &str, namespace: &str) -> Result<Vec<String>> {
    let file = home.join("data").join(id).join("storage").join(format!("ns-{namespace}.kv"));
    let bytes = std::fs::read(&file).map_err(|error| format!("{}: {error}", file.display()))?;
    let mut rest = bytes.get(16..).ok_or("the storage has no header")?;
    let mut keys = Vec::new();
    while let Some((lengths, after)) = rest.split_first_chunk::<8>() {
        let length = |at: usize| u32::from_le_bytes([lengths[at], lengths[at + 1], lengths[at + 2], lengths[at + 3]]) as usize;
        let (key, value) = (length(0), length(4));
        keys.push(String::from_utf8_lossy(after.get(..key).ok_or("the storage ends within a key")?).into_owned());
        rest = after.get(key + value..).ok_or("the storage ends within a value")?;
    }
    Ok(keys)
}

/// The CRC-32 the host's storage keeps of each file.
fn crc32(parts: &[&[u8]]) -> u32 {
    let mut crc = 0xffff_ffffu32;
    for &byte in parts.iter().flat_map(|part| part.iter()) {
        crc ^= u32::from(byte);
        for _ in 0..8 {
            crc = (crc >> 1) ^ (0xedb8_8320 & (crc & 1).wrapping_neg());
        }
    }
    !crc
}

/// Opens the @Protonn DM and reads its author lines, as [`author_lines`].
fn read_author_lines(phoenix: &Phoenix, captures: &Path, name: &str) -> Result<Vec<(String, String)>> {
    let (capture, lines) = capture_author_lines(phoenix, captures, name)?;
    Ok(author_lines(&capture, &lines))
}

/// Opens the @Protonn DM and captures it once its author lines are drawn.
fn capture_author_lines(phoenix: &Phoenix, captures: &Path, name: &str) -> Result<(screen::Capture, Vec<screen::Line>)> {
    let window = open_the_test_dm(phoenix, captures, name)?;
    thread::sleep(Duration::from_secs(8));
    author_lines_now(window, captures, name)
}

/// Captures the open conversation at its newest messages, saved as `name`.
fn author_lines_now(window: HWND, captures: &Path, name: &str) -> Result<(screen::Capture, Vec<screen::Line>)> {
    let mut capture = screen::capture(window)?;
    let mut lines = screen::read_text(&capture)?;
    // Phoenix sometimes opens the conversation at older messages.
    if let Some(older) = lines.iter().find(|line| line.text.contains("Viewing Older Messages")) {
        // "Jump to Present" is the button right of the notice.
        let (_, y) = older.center();
        screen::click(window, older.right + 70, y);
        thread::sleep(Duration::from_secs(5));
        capture = screen::capture(window)?;
        lines = screen::read_text(&capture)?;
    }
    capture.save(&captures.join(format!("{name}.bmp")));
    Ok((capture, lines))
}

/// One author line as the OCR read it: the pieces of text on the row, left
/// to right.
struct AuthorRow<'a> {
    column: i32,
    pieces: Vec<&'a screen::Line>,
}

impl AuthorRow<'_> {
    /// The name and the time. The OCR often reads both as one piece, so a
    /// lone piece is split before its first word starting with a digit.
    /// A name in a display name font is sometimes not read at all; then
    /// the name is empty.
    fn name_and_time(&self) -> (String, String) {
        let first = self.pieces[0];
        if (first.x - self.column).abs() >= 10 {
            return (String::new(), self.text(0));
        }
        if self.pieces.len() > 1 {
            return (first.text.clone(), self.text(1));
        }
        let words: Vec<&str> = first.text.split_whitespace().collect();
        let at = words.iter().position(|word| word.starts_with(|c: char| c.is_ascii_digit())).unwrap_or(words.len());
        (words[..at].join(" "), words[at..].join(" "))
    }

    /// The pieces from `from` on, joined.
    fn text(&self, from: usize) -> String {
        self.pieces[from..].iter().map(|piece| piece.text.as_str()).collect::<Vec<_>>().join(" ")
    }

    /// Where the name is drawn, as `(left, top, right, bottom)`: from the
    /// column to the time, or over the whole piece when the OCR read the
    /// name and the time as one.
    fn name_box(&self) -> (i32, i32, i32, i32) {
        let first = self.pieces[0];
        let time = self.pieces.iter().find(|piece| piece.x > self.column + 30);
        let right = time.map_or(first.right, |time| time.x - 6);
        (self.column, first.y - 3, right, first.bottom + 3)
    }
}

/// The author lines drawn in `capture`: rows of text in the message column
/// beside the top of an avatar (content lines have the avatar above them),
/// holding a digit of the time.
fn author_rows<'a>(capture: &screen::Capture, lines: &'a [screen::Line]) -> Vec<AuthorRow<'a>> {
    let column = lines
        .iter()
        // The placeholder, which the OCR sometimes reads without its space.
        .filter(|line| line.text.replace(' ', "").contains("Message@"))
        .map(|line| line.x)
        .min()
        .unwrap_or(i32::MAX);
    let bright = |rows: std::ops::Range<i32>| {
        (column - 48..column - 12)
            .flat_map(|x| rows.clone().map(move |y| (x, y)))
            .filter(|&(x, y)| x >= 0 && y >= 0 && x < capture.width && y < capture.height)
            .filter(|&(x, y)| capture.pixel(x, y).iter().any(|&part| part > 90))
            .count()
    };
    // An avatar fills about 360 pixels of the 36 by 16 looked at; the
    // icon of a system message, such as a pin, about 110.
    let avatar = |y: i32| bright(y - 2..y + 14) > 200 && bright(y - 16..y - 6) < 5;
    let mut starts: Vec<&screen::Line> =
        lines.iter().filter(|line| line.x > column - 10 && line.x < column + 500 && avatar(line.y)).collect();
    starts.sort_by_key(|line| (line.y, line.x));
    let mut rows: Vec<AuthorRow> = Vec::new();
    for line in starts {
        match rows.last_mut() {
            Some(row) if (row.pieces[0].y - line.y).abs() < 10 => row.pieces.push(line),
            _ => rows.push(AuthorRow { column, pieces: vec![line] }),
        }
    }
    for row in &mut rows {
        row.pieces.sort_by_key(|piece| piece.x);
    }
    rows.retain(|row| row.name_and_time().1.chars().any(|c| c.is_ascii_digit()));
    rows
}

/// The author lines drawn in `capture`, as `(name, time)`.
fn author_lines(capture: &screen::Capture, lines: &[screen::Line]) -> Vec<(String, String)> {
    author_rows(capture, lines).iter().map(AuthorRow::name_and_time).collect()
}

/// How many pixels in a box `test` holds for.
fn pixels_where(capture: &screen::Capture, (left, top, right, bottom): (i32, i32, i32, i32), test: impl Fn([u8; 3]) -> bool) -> usize {
    (top.max(0)..bottom.min(capture.height))
        .flat_map(|y| (left.max(0)..right.min(capture.width)).map(move |x| (x, y)))
        .filter(|&(x, y)| test(capture.pixel(x, y)))
        .count()
}

/// Whether every author line's name is drawn with pixels `test` holds for.
fn names_drawn(phoenix: &Phoenix, captures: &Path, name: &str, test: impl Fn([u8; 3]) -> bool + Copy) -> Result {
    let (capture, lines) = capture_author_lines(phoenix, captures, name)?;
    let boxes: Vec<_> = author_rows(&capture, &lines).iter().map(AuthorRow::name_box).collect();
    let counts: Vec<usize> = boxes.iter().map(|&area| pixels_where(&capture, area, test)).collect();
    if !counts.is_empty() && counts.iter().all(|&count| count > 20) {
        Ok(())
    } else {
        Err(format!("the names at {boxes:?} have {counts:?} pixels of the colour"))
    }
}

/// CustomUserColors, seeded with a red for Protonn: every author line's
/// name is drawn red.
fn colour_listed_users(phoenix: &Phoenix, captures: &Path) -> Result {
    names_drawn(phoenix, captures, "custom-user-colors", |[r, g, b]| r > 180 && g < 90 && b < 90)
}

/// IrcColors: every author line's name is drawn in a strong colour, which
/// the theme's name colour is not.
fn colour_every_user(phoenix: &Phoenix, captures: &Path) -> Result {
    names_drawn(phoenix, captures, "irc-colors", |pixel| pixel.iter().max().unwrap_or(&0) - pixel.iter().min().unwrap_or(&0) > 120)
}

/// CustomTimestamps, seeded with `YYYY/MM/DD HH:mm:ss`, as it was saved
/// before there were styles to pick from: every author line's time is
/// written so.
fn write_times_as_set(phoenix: &Phoenix, captures: &Path) -> Result {
    let authors = read_author_lines(phoenix, captures, "custom-timestamps")?;
    // The OCR drops some spaces and colons between the parts, and now and
    // then the time after the date, so a time starting with the year is
    // enough: Phoenix's own formats never do.
    let as_set = |time: &str| {
        let bytes = time.as_bytes();
        bytes.len() > 5 && bytes[..4].iter().all(u8::is_ascii_digit) && bytes[4] == b'/'
    };
    if !authors.is_empty() && authors.iter().all(|(_, time)| as_set(time)) {
        Ok(())
    } else {
        Err(format!("the author lines read {authors:?}, not with times as YYYY/MM/DD HH:mm:ss"))
    }
}

/// Timezones, seeded with UTC+5:30 for Protonn: author lines' times are
/// followed by Protonn's. Lines the OCR read too poorly to find both times
/// in are skipped; none may show a wrong time, and one must show both.
fn show_their_time(phoenix: &Phoenix, captures: &Path) -> Result {
    let authors = read_author_lines(phoenix, captures, "timezones")?;
    // `02:52 · 08:22`; the OCR may drop the dot or a colon, so the second
    // time is checked against the first. The test machine's own zone is
    // never UTC+5:30 itself, or both would be the same.
    let times = |time: &str| -> Vec<i32> {
        time.split(|c: char| !c.is_ascii_digit() && c != ':')
            .map(|part| part.replace(':', ""))
            .filter(|digits| (3..=4).contains(&digits.len()))
            .filter_map(|digits| {
                let (hours, minutes) = digits.split_at(digits.len() - 2);
                Some(hours.parse::<i32>().ok()? * 60 + minutes.parse::<i32>().ok()?)
            })
            .collect()
    };
    let read: Vec<Vec<i32>> = authors.iter().map(|(_, time)| times(time)).filter(|times| times.len() >= 2).collect();
    let offset = (330 - local_offset_minutes()).rem_euclid(1440);
    if !read.is_empty() && read.iter().all(|times| (times[1] - times[0]).rem_euclid(1440) == offset) {
        Ok(())
    } else {
        Err(format!("the author lines read {authors:?}, without the time at UTC+5:30 after the time"))
    }
}

/// This machine's offset from UTC now, in minutes.
fn local_offset_minutes() -> i32 {
    /// `TIME_ZONE_INFORMATION`: the biases, the names and dates between.
    #[repr(C)]
    struct Zone {
        bias: i32,
        standard_name: [u16; 32],
        standard_date: [u16; 8],
        standard_bias: i32,
        daylight_name: [u16; 32],
        daylight_date: [u16; 8],
        daylight_bias: i32,
    }
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetTimeZoneInformation(zone: *mut Zone) -> u32;
    }
    let mut zone = Zone {
        bias: 0,
        standard_name: [0; 32],
        standard_date: [0; 8],
        standard_bias: 0,
        daylight_name: [0; 32],
        daylight_date: [0; 8],
        daylight_bias: 0,
    };
    // SAFETY: fills the owned struct.
    let kind = unsafe { GetTimeZoneInformation(&mut zone) };
    // 2 is TIME_ZONE_ID_DAYLIGHT.
    -(zone.bias + if kind == 2 { zone.daylight_bias } else { zone.standard_bias })
}

/// PinIcon: author lines of messages that are not pinned carry no pin.
/// (Pinning a message in the test DM would leave a notice there, so a pin
/// being drawn is covered by the unit tests and the host's own check of
/// the pinned flag.)
fn pin_nothing_unpinned(phoenix: &Phoenix, captures: &Path) -> Result {
    let authors = read_author_lines(phoenix, captures, "pin-icon")?;
    if !authors.is_empty() && authors.iter().all(|(name, time)| !name.contains('📌') && !time.contains('📌')) {
        Ok(())
    } else {
        Err(format!("the author lines read {authors:?}"))
    }
}

/// Opens a server channel (read only, see [`crate::live::open_server_channel`])
/// and returns what the plugin logged after `prefix`, in quotes, once it
/// has, and the channel as drawn then.
fn read_server_channel(
    phoenix: &Phoenix,
    captures: &Path,
    name: &str,
    prefix: &str,
) -> Result<(Vec<String>, screen::Capture, Vec<screen::Line>)> {
    let (window, title) = crate::live::open_server_channel(phoenix, captures, name)?;
    read_open_channel(phoenix, window, &title, captures, name, prefix)
}

/// What the plugin logged after `prefix`, in quotes, once it has, and the
/// server channel open in `window` as drawn then.
fn read_open_channel(
    phoenix: &Phoenix,
    window: HWND,
    title: &str,
    captures: &Path,
    name: &str,
    prefix: &str,
) -> Result<(Vec<String>, screen::Capture, Vec<screen::Line>)> {
    let quoted = |log: &str| -> Vec<String> {
        log.lines()
            .filter_map(|line| line.split_once(prefix))
            .filter_map(|(_, rest)| rest.strip_prefix('"')?.split_once('"').map(|(text, _)| text.to_owned()))
            .collect()
    };
    let deadline = Instant::now() + Duration::from_secs(30);
    while quoted(&phoenix.log()).is_empty() && Instant::now() < deadline {
        thread::sleep(Duration::from_secs(1));
    }
    // The answers are drawn a frame after they come.
    thread::sleep(Duration::from_secs(3));
    let capture = screen::capture(window)?;
    capture.save(&captures.join(format!("{name}.bmp")));
    let lines = screen::read_text(&capture)?;
    let logged = quoted(&phoenix.log());
    if logged.is_empty() {
        return Err(format!("{title}: the plugin never logged \"{prefix}\""));
    }
    Ok((logged, capture, lines))
}

/// The first of `texts` the OCR read as a tag on an author line: right
/// before the time, with only the dot between. Case and spaces are
/// ignored, which the OCR drops and adds in small text, and so is anything
/// that is not a letter or digit, such as the dot.
fn tag_drawn(lines: &[screen::Line], texts: &[String]) -> Option<String> {
    let squash = |text: &str| text.chars().filter(|c| c.is_alphanumeric()).collect::<String>().to_lowercase();
    let read: Vec<String> = lines.iter().map(|line| squash(&line.text)).collect();
    texts
        .iter()
        .find(|text| {
            let text = squash(text);
            !text.is_empty()
                && read.iter().any(|line| {
                    line.match_indices(&text).any(|(at, _)| {
                        let after = &line[at + text.len()..];
                        after.starts_with(|c: char| c.is_ascii_digit()) || after.starts_with("today") || after.starts_with("yesterday")
                    })
                })
        })
        .cloned()
}

/// ShowRolesInChat, seeded to show bots' roles too: in a server channel,
/// a role it logged showing is drawn before an author line's time.
fn show_highest_roles(phoenix: &Phoenix, captures: &Path) -> Result {
    let (roles, _, lines) = read_server_channel(phoenix, captures, "show-roles-in-chat", "showed the role ")?;
    match tag_drawn(&lines, &roles) {
        Some(role) => {
            println!("show-roles-in-chat: logged {roles:?}; \"{role}\" is drawn");
            Ok(())
        }
        None => Err(format!("the roles {roles:?} were shown, but none is drawn")),
    }
}

/// MoreUserTags: in a server channel, a tag it logged is drawn before an
/// author line's time, and one after a name in the member list.
fn tag_moderators(phoenix: &Phoenix, captures: &Path) -> Result {
    let first = |window: HWND, title: &str| -> Result {
        let (tags, _, lines) = read_open_channel(phoenix, window, title, captures, "more-user-tags", "tagged an author line ")?;
        match tag_drawn(&lines, &tags) {
            Some(tag) => {
                println!("more-user-tags: logged {tags:?}; \"{tag}\" is drawn");
                Ok(())
            }
            None => Err(format!("the tags {tags:?} were given, but none is drawn")),
        }
    };
    in_a_member_list(phoenix, captures, "more-user-tags", "tagged a member row ", first, |tags, rows| {
        let tag = member_tag_drawn(rows, tags)?;
        Some(format!("logged {tags:?} in the member list; \"{tag}\" is drawn there"))
    })
}

/// PlatformIndicators, seeded to show words: in a server channel's member
/// list, the devices it logged showing are drawn after a name.
fn show_devices(phoenix: &Phoenix, captures: &Path) -> Result {
    in_a_member_list(phoenix, captures, "platform-indicators", "showed the devices ", |_, _| Ok(()), |tags, rows| {
        let tag = member_tag_drawn(rows, tags)?;
        Some(format!("logged {tags:?}; \"{tag}\" is drawn"))
    })
}

/// ShowTimeoutDuration, with the probe giving every member a timeout of an
/// hour and a half: the time left, a little under that, is drawn after a
/// name in a server channel's member list.
fn count_a_timeout_down(phoenix: &Phoenix, captures: &Path) -> Result {
    let squash = |text: &str| text.chars().filter(|c| c.is_alphanumeric()).collect::<String>().to_lowercase();
    in_a_member_list(phoenix, captures, "show-timeout-duration", "showed a timeout ", |_, _| Ok(()), |tags, rows| {
        // "1h 29m", read with its spaces or without, and its 1 sometimes as
        // an l. The name before it is not always read, red on the dark list.
        let row = rows.iter().find(|row| {
            let text = squash(&row.text).replace(['l', 'i'], "1");
            !tags.is_empty() && ["1h30m", "1h29m", "1h28m", "1h27m"].iter().any(|left| text.contains(left))
        })?;
        Some(format!("logged {tags:?}; the row reads \"{}\"", row.text))
    })
}

/// The most servers a member list check opens when no server is named: a
/// big server's list may show only a bot or two, with names too long for
/// what a plugin adds to them, and the account's own name may be drawn in
/// a font the OCR cannot read.
const MEMBER_LIST_SERVERS: usize = 6;

/// Reads the member list of a server channel for a plugin that logs
/// `prefix` and a quoted text when it draws something there. `first` runs
/// in the first server's channel before its list is read. `judge` is given
/// what the plugin logged and the lines read in the list, and says what it
/// found drawn, if anything. Without a server named by
/// `PROTONCORD_LIVE_SERVER`, servers are tried down the server list until
/// `judge` finds it; each is only read.
fn in_a_member_list(
    phoenix: &Phoenix,
    captures: &Path,
    name: &str,
    prefix: &str,
    mut first: impl FnMut(HWND, &str) -> Result,
    judge: impl Fn(&[String], &[screen::Line]) -> Option<String>,
) -> Result {
    let mut tried = Vec::new();
    let found = crate::live::visit_server_channels(phoenix, captures, name, MEMBER_LIST_SERVERS, |window, title| {
        if tried.is_empty() {
            first(window, title)?;
        }
        let shot = if tried.is_empty() { format!("{name}-members") } else { format!("{name}-members-{}", tried.len() + 1) };
        let (logged, rows) = read_member_list(phoenix, window, captures, &shot, prefix)?;
        if let Some(found) = judge(&logged, &rows) {
            println!("{name}: {found}");
            return Ok(true);
        }
        let read: Vec<&str> = rows.iter().map(|row| row.text.as_str()).collect();
        let why = if logged.is_empty() { format!("the plugin never logged \"{prefix}\"") } else { format!("logged {logged:?}") };
        println!("{name}: {title}: {why}, but the member list reads {read:?}");
        tried.push(format!("{title}: {why}; the list reads {read:?}"));
        Ok(false)
    })?;
    if found { Ok(()) } else { Err(format!("no member list shows what the plugin drew: {tried:?}")) }
}

/// Shows the member list of the server channel open in `window`, waits for
/// the plugin to log `prefix` and a quoted text, captures the list as
/// `name` and hides the list again if it was hidden. Returns the texts
/// logged, none if the plugin logged nothing, and the lines read in the
/// list's column. Only the member list's
/// button is clicked; the window is widened so the list has room.
fn read_member_list(
    phoenix: &Phoenix,
    window: HWND,
    captures: &Path,
    name: &str,
    prefix: &str,
) -> Result<(Vec<String>, Vec<screen::Line>)> {
    screen::resize(window, 1700, 1100);
    thread::sleep(Duration::from_secs(4));
    let capture = screen::capture(window)?;
    let lines = screen::read_text(&capture)?;
    // The channel's search box, right of the member list's button.
    let search = lines
        .iter()
        .filter(|line| line.text.starts_with("Search") && line.x > capture.width / 2 && line.y < 120)
        .min_by_key(|line| line.y)
        .ok_or("the channel's search box is not showing")?
        .clone();
    let column = search.x - 60;
    // The list's group headings: "Online — 5", "Offline — 4", a role's.
    let listed = |lines: &[screen::Line]| {
        lines.iter().any(|line| {
            line.x >= column && (line.text.contains('—') || line.text.starts_with("Online") || line.text.starts_with("Offline"))
        })
    };
    let hidden = !listed(&lines);
    let toggle = (search.x - 36, search.center().1);
    if hidden {
        screen::click(window, toggle.0, toggle.1);
    }
    let quoted = |log: &str| -> Vec<String> {
        log.lines()
            .filter_map(|line| line.split_once(prefix))
            .filter_map(|(_, rest)| rest.strip_prefix('"')?.split_once('"').map(|(text, _)| text.to_owned()))
            .collect()
    };
    let deadline = Instant::now() + Duration::from_secs(30);
    while quoted(&phoenix.log()).is_empty() && Instant::now() < deadline {
        thread::sleep(Duration::from_secs(1));
    }
    // The answers are drawn a frame after they come.
    thread::sleep(Duration::from_secs(3));
    let capture = screen::capture(window)?;
    capture.save(&captures.join(format!("{name}.bmp")));
    let lines = screen::read_text(&capture)?;
    if hidden {
        screen::click(window, toggle.0, toggle.1);
        thread::sleep(Duration::from_secs(2));
        let after = screen::capture(window)?;
        if listed(&screen::read_text(&after)?) {
            return Err("the member list did not hide again".into());
        }
    }
    if !listed(&lines) {
        return Err("the member list did not show".into());
    }
    // Empty when the plugin drew nothing in this list.
    let logged = quoted(&phoenix.log());
    Ok((logged, column_text(&capture, column.max(0))?))
}

/// The lines of `capture` right of `left`, read at twice the size: the OCR
/// misses some of the member list's small coloured names at their own size.
/// Places are in the capture's own pixels.
fn column_text(capture: &screen::Capture, left: i32) -> Result<Vec<screen::Line>> {
    let (width, height) = ((capture.width - left) * 2, capture.height * 2);
    let mut pixels = Vec::with_capacity((width * height * 4) as usize);
    for y in 0..height {
        for x in 0..width {
            let at = (((y / 2) * capture.width + left + x / 2) * 4) as usize;
            pixels.extend_from_slice(&capture.pixels[at..at + 4]);
        }
    }
    let lines = screen::read_text(&screen::Capture { width, height, pixels })?;
    Ok(lines
        .into_iter()
        .map(|line| screen::Line {
            x: left + line.x / 2,
            y: line.y / 2,
            right: left + line.right / 2,
            bottom: line.bottom / 2,
            text: line.text,
        })
        .collect())
}

/// The first of `texts` the OCR read after a name in the member list, with
/// a name before it (a badge may follow). Case, spaces and anything that
/// is not a letter or digit, such as the dot, are ignored.
fn member_tag_drawn(rows: &[screen::Line], texts: &[String]) -> Option<String> {
    let squash = |text: &str| text.chars().filter(|c| c.is_alphanumeric()).collect::<String>().to_lowercase();
    texts
        .iter()
        .find(|text| {
            let text = squash(text);
            !text.is_empty()
                && rows.iter().any(|row| {
                    let row = squash(&row.text);
                    row.find(&text).is_some_and(|at| at > 0)
                })
        })
        .cloned()
}

/// Shows the member list of the server channel open in `window` and opens
/// its members' profiles one at a time, from the top, by clicking their
/// rows: up to `most` of them, until `done` says so. Each profile is
/// captured as `name-profile-N`, read, and closed with Escape before the
/// next is opened; the list is hidden again if it was hidden. Returns what
/// was read in each profile. Nothing else is clicked.
fn member_profiles(
    phoenix: &Phoenix,
    window: HWND,
    captures: &Path,
    name: &str,
    most: usize,
    done: impl Fn(&Phoenix) -> bool,
) -> Result<Vec<Vec<screen::Line>>> {
    screen::resize(window, 1700, 1100);
    thread::sleep(Duration::from_secs(4));
    let capture = screen::capture(window)?;
    let lines = screen::read_text(&capture)?;
    let search = lines
        .iter()
        .filter(|line| line.text.starts_with("Search") && line.x > capture.width / 2 && line.y < 120)
        .min_by_key(|line| line.y)
        .ok_or("the channel's search box is not showing")?
        .clone();
    let column = search.x - 60;
    let heading = |line: &screen::Line| line.text.contains('—') || line.text.starts_with("Online") || line.text.starts_with("Offline");
    let listed = |lines: &[screen::Line]| lines.iter().any(|line| line.x >= column && heading(line));
    let hidden = !listed(&lines);
    let toggle = (search.x - 36, search.center().1);
    if hidden {
        screen::click(window, toggle.0, toggle.1);
        thread::sleep(Duration::from_secs(3));
    }
    // One place per member: a row's name, not its status under it, and no
    // group heading.
    let read_members = || -> Result<(screen::Capture, Vec<(i32, i32)>)> {
        let list = screen::capture(window)?;
        let rows = column_text(&list, column.max(0))?;
        let mut members: Vec<(i32, i32)> = Vec::new();
        for row in rows.iter().filter(|row| row.y > search.bottom + 20 && row.y < list.height - 40 && !heading(row)) {
            if members.last().is_none_or(|&(_, y)| row.center().1 - y > 30) {
                members.push((row.x + 10, row.center().1));
            }
        }
        Ok((list, members))
    };
    // Discord sends the list's groups a few at a time: wait until no more
    // members come for six seconds, at most half a minute.
    let (mut list, mut members) = read_members()?;
    let deadline = Instant::now() + Duration::from_secs(30);
    let mut settled = Instant::now();
    while Instant::now() < deadline && settled.elapsed() < Duration::from_secs(6) {
        thread::sleep(Duration::from_secs(2));
        let (now, more) = read_members()?;
        if more.len() > members.len() {
            (list, members) = (now, more);
            settled = Instant::now();
        }
    }
    list.save(&captures.join(format!("{name}-members.bmp")));
    let mut read = Vec::new();
    for (index, &(x, y)) in members.iter().take(most).enumerate() {
        screen::click(window, x, y);
        thread::sleep(Duration::from_secs(3));
        let profile = screen::capture(window)?;
        profile.save(&captures.join(format!("{name}-profile-{index}.bmp")));
        read.push(screen::read_text(&profile)?);
        screen::press_escape(window);
        thread::sleep(Duration::from_secs(1));
        if done(phoenix) {
            break;
        }
    }
    if hidden {
        screen::click(window, toggle.0, toggle.1);
        thread::sleep(Duration::from_secs(2));
    }
    if read.is_empty() {
        return Err(format!("no member was read in the member list; see {name}-members.bmp"));
    }
    Ok(read)
}

/// Opens the profiles of the authors on the author lines of the channel
/// open in `window`, from the bottom up, by clicking their names: up to
/// `most`, until `done` says so. An author line is found by the time it
/// ends with ("Yesterday at 17:01", "29/09/2026 18:25"), and clicked near
/// its start, the name. Each profile is captured as
/// `name-author-profile-N`, read, and closed with Escape. Nothing else is
/// clicked.
fn author_profiles(
    window: HWND,
    captures: &Path,
    name: &str,
    most: usize,
    done: impl Fn() -> bool,
) -> Result<Vec<Vec<screen::Line>>> {
    let channel = screen::capture(window)?;
    channel.save(&captures.join(format!("{name}-authors.bmp")));
    let lines = screen::read_text(&channel)?;
    // The OCR reads an author line as one line: the name, any tag, then
    // the time. A line that is only a time (an embed's footer) is not one.
    // The OCR sometimes runs the date and the time together.
    let author_line = |text: &str| {
        let words: Vec<&str> = text.split_whitespace().collect();
        let clock = |word: &str| {
            let tail: Vec<char> = word.chars().rev().take(5).collect();
            tail.len() == 5 && tail[2] == ':' && [0, 1, 3, 4].iter().all(|&at| tail[at].is_ascii_digit())
        };
        words.len() >= 3
            && words.last().is_some_and(|last| clock(last))
            && words.first().is_some_and(|first| !first.starts_with(|c: char| c.is_ascii_digit()))
    };
    let mut names: Vec<&screen::Line> = lines.iter().filter(|line| line.x > 380 && author_line(&line.text)).collect();
    names.sort_by_key(|piece| std::cmp::Reverse(piece.y));
    let mut read = Vec::new();
    for (index, author) in names.iter().take(most).enumerate() {
        screen::click(window, author.x + ((author.right - author.x) / 2).min(20), author.center().1);
        thread::sleep(Duration::from_secs(3));
        let profile = screen::capture(window)?;
        profile.save(&captures.join(format!("{name}-author-profile-{index}.bmp")));
        read.push(screen::read_text(&profile)?);
        screen::press_escape(window);
        thread::sleep(Duration::from_secs(1));
        if done() {
            break;
        }
    }
    Ok(read)
}

/// AlwaysExpandRoles: members' profiles are opened from a server channel's
/// member list, then from its author lines (read only), until one has more
/// roles than fit in two rows.
/// The host logs that it showed them all, and that profile shows no View
/// All Roles or "View N more" pill.
fn expand_the_roles(phoenix: &Phoenix, captures: &Path) -> Result {
    const SHOWN: &str = "a role list shows all";
    let (window, _) = crate::live::open_server_channel(phoenix, captures, "always-expand-roles")?;
    let mut profiles = member_profiles(phoenix, window, captures, "always-expand-roles", 12, |phoenix| phoenix.log().contains(SHOWN))?;
    if !phoenix.log().contains(SHOWN) {
        // Few members may be online: authors in the channel have profiles
        // with the server's roles too.
        profiles.extend(author_profiles(window, captures, "always-expand-roles", 8, || phoenix.log().contains(SHOWN))?);
    }
    let log = phoenix.log();
    let line = log.lines().find(|line| line.contains(SHOWN)).ok_or_else(|| {
        format!("none of the {} profiles opened had more roles than fit; see always-expand-roles-profile-*.bmp", profiles.len())
    })?;
    let last = profiles.last().expect("member_profiles returns at least one");
    let pill = last.iter().find(|piece| {
        let text = piece.text.to_lowercase();
        text.contains("view all roles") || (text.starts_with("view ") && text.ends_with(" more"))
    });
    if let Some(pill) = pill {
        return Err(format!("the profile still shows \"{}\"; see always-expand-roles-profile-{}.bmp", pill.text, profiles.len() - 1));
    }
    println!("always-expand-roles: {}", line.split_once("[client]").map_or(line, |(_, rest)| rest.trim()));
    Ok(())
}

/// The row of the member list whose text has all of `words`, ignoring
/// case, spaces and anything not a letter or digit.
fn member_row_with<'a>(rows: &'a [screen::Line], words: &[&str]) -> Option<&'a screen::Line> {
    let squash = |text: &str| text.chars().filter(|c| c.is_alphanumeric()).collect::<String>().to_lowercase();
    rows.iter().find(|row| {
        let text = squash(&row.text);
        words.iter().all(|word| text.contains(&squash(word)))
    })
}

/// ShowSongName, with the probe having every member listen to "Probe Song"
/// on Spotify: in a server channel's member list, the line under a name
/// reads "Listening to Probe Song".
fn name_the_song(phoenix: &Phoenix, captures: &Path) -> Result {
    in_a_member_list(phoenix, captures, "show-song-name", "showed a song ", |_, _| Ok(()), |lines, rows| {
        let row = member_row_with(rows, &["Listening to Probe Song"]).filter(|_| !lines.is_empty())?;
        Some(format!("logged {lines:?}; a row reads \"{}\"", row.text))
    })
}

/// BetterActivities, with the probe having every member play Chess and
/// watch Jazz: in a server channel's member list, the line under a name
/// lists both, where Phoenix shows only the first. (The icons after the
/// name are symbols the OCR does not read; the captures show them.)
fn list_the_activities(phoenix: &Phoenix, captures: &Path) -> Result {
    in_a_member_list(phoenix, captures, "better-activities", "with the line ", |_, _| Ok(()), |lines, rows| {
        let row = member_row_with(rows, &["Playing Chess", "Watching Jazz"]).filter(|_| !lines.is_empty())?;
        Some(format!("logged the lines {lines:?}; a row reads \"{}\"", row.text))
    })
}

/// RoleColorEverywhere: in a server channel, the roles read from Phoenix's
/// client state agree with the colours Phoenix gives names itself. (Phoenix
/// colours every name whose member it has loaded, so a plain name to colour
/// is covered by the unit tests.)
fn colour_as_roles(phoenix: &Phoenix, captures: &Path) -> Result {
    crate::live::open_server_channel(phoenix, captures, "role-color-everywhere")?;
    const AGREES: &str = "a name's own colour is its top role's";
    let deadline = Instant::now() + Duration::from_secs(30);
    while !phoenix.log().contains(AGREES) && Instant::now() < deadline {
        thread::sleep(Duration::from_secs(1));
    }
    let log = phoenix.log();
    if let Some(differs) = log.lines().find(|line| line.contains("is not its top role's")) {
        return Err(format!("a role colour read differs from Phoenix's: {differs}"));
    }
    if !log.contains(AGREES) {
        return Err("no coloured name was checked against its roles".into());
    }
    println!("role-color-everywhere: {AGREES}");
    Ok(())
}

/// ShowMeYourName: every author line shows a name and, in brackets, a
/// username. The test account's name is drawn in a display name font the
/// OCR reads loosely, so only the brackets are looked for.
fn show_usernames(phoenix: &Phoenix, captures: &Path) -> Result {
    let authors = read_author_lines(phoenix, captures, "show-me-your-name")?;
    if !authors.is_empty() && authors.iter().all(|(name, _)| name.contains(['(', '['])) {
        Ok(())
    } else {
        Err(format!("the author lines read {authors:?}, without a username in brackets"))
    }
}

/// Sends a line the render check changes and one it hides, and checks
/// both are drawn as it says.
fn draw_and_hide(phoenix: &Phoenix, captures: &Path) -> Result {
    let window = open_the_test_dm(phoenix, captures, "render")?;
    let (line, lines) = send_another(window, captures, "render", "render check")?;
    let stamp = line.rsplit(' ').next().unwrap_or_default();
    let shown = stamped_line(&lines, &line)?;
    if !shown.contains(&format!("render check drawn {stamp}")) {
        return Err(format!("the sent line reads \"{shown}\", not as the renderer draws it"));
    }
    match below(&lines, stamp)?.first() {
        Some(next) if next.text.contains("render accessory check") => {}
        next => return Err(format!("the line under the sent one reads {:?}, not the renderer's", next.map(|line| &line.text))),
    }
    send_hidden(window, captures, "hide", "hide check")?;
    reply_to_a_line_hidden_later(window, captures)
}

/// Sends a line, then one the renderer hides once it has been answered,
/// and answers that one with a reply, which makes the renderer hide it.
/// The reply must then read as the next line of the first: no header
/// quoting the hidden line, and no author line of its own, as a reply to a
/// blocked user's message between two of someone's messages. Checked again
/// with the mouse over the reply, which draws its row again.
fn reply_to_a_line_hidden_later(window: HWND, captures: &Path) -> Result {
    let (first, _) = send_another(window, captures, "group-first", "group check")?;
    let (target, lines) = send_another(window, captures, "group-target", "late hide check")?;
    pick_from_the_menu(window, captures, "group-reply", &target, &lines, "Reply")?;
    let (reply, _) = send_another(window, captures, "group-reply", "hide now check")?;
    let stamp = |line: &str| line.rsplit(' ').next().unwrap_or_default().to_owned();
    let grouped = |name: &str| -> Result<screen::Line> {
        let lines = shown(window, captures, name)?;
        if lines.iter().any(|shown| shown.text.contains(&stamp(&target))) {
            return Err(format!("the hidden line, or a header quoting it, is shown; see {name}.bmp"));
        }
        let find = |line: &str| {
            lines
                .iter()
                .filter(|shown| shown.text.contains(&stamp(line)))
                .max_by_key(|shown| shown.y)
                .cloned()
                .ok_or_else(|| format!("\"{line}\" is not shown; see {name}.bmp"))
        };
        let (first, reply) = (find(&first)?, find(&reply)?);
        let between: Vec<&str> = lines
            .iter()
            .filter(|shown| shown.y > first.y + 4 && shown.y < reply.y - 4 && shown.right > first.x - 60)
            .map(|shown| shown.text.as_str())
            .collect();
        if !between.is_empty() {
            return Err(format!("{between:?} is drawn between the reply and the line before the hidden one; see {name}.bmp"));
        }
        Ok(reply)
    };
    let shown_reply = grouped("group-shown")?;
    let (x, y) = shown_reply.center();
    screen::hover(window, x, y);
    grouped("group-hovered")?;
    println!("A reply to a hidden line reads as the next line of the one before it.");
    Ok(())
}

/// Sends `text`, which a plugin should hide, and then a line it leaves
/// alone, and checks only the second is shown: a line missing because it
/// never went would leave the second missing too.
fn send_hidden(window: HWND, captures: &Path, name: &str, text: &str) -> Result {
    let (hidden, _) = send_another(window, captures, name, text)?;
    let (shown, lines) = send_another(window, captures, &format!("{name}-after"), "shown after check")?;
    if lines.iter().any(|line| line.text.contains("could not be delivered")) {
        return Err("a line could not be delivered".into());
    }
    stamped_line(&lines, &shown)?;
    match stamped_line(&lines, &hidden) {
        Ok(line) => Err(format!("the line to hide is shown: \"{line}\"")),
        Err(_) => Ok(()),
    }
}

/// Sends a Canary link and checks it is drawn as a discord.com link.
fn send_a_canary_link(phoenix: &Phoenix, captures: &Path) -> Result {
    let (line, lines) =
        send_a_line(phoenix, captures, "normalize", "normalize check https://canary.discord.com/channels/@me")?;
    let shown = stamped_line(&lines, &line)?;
    if shown.contains("canary") || !shown.contains("https://discord.com/channels/@me") {
        return Err(format!("the sent line reads \"{shown}\", not the plain link"));
    }
    Ok(())
}

/// Sends `text` and checks the line under it reads `under`.
fn send_with_a_line_under(phoenix: &Phoenix, captures: &Path, name: &str, text: &str, under: &str) -> Result {
    let (line, lines) = send_a_line(phoenix, captures, name, text)?;
    let stamp = line.rsplit(' ').next().unwrap_or_default();
    match below(&lines, stamp)?.first() {
        Some(next) if next.text.contains(under) => Ok(()),
        next => Err(format!("the line under the sent one reads {:?}, not \"{under}\"", next.map(|line| &line.text))),
    }
}

/// Sends a line ending in a tone indicator and checks it is spelled out.
fn send_a_tone_indicator(phoenix: &Phoenix, captures: &Path) -> Result {
    // OCR reads the small line's slash as a quote.
    send_with_a_line_under(phoenix, captures, "tone", "tone check /j", "j: joking")
}

/// Sends an amount in kilometres and checks it is converted to miles.
fn send_an_amount(phoenix: &Phoenix, captures: &Path) -> Result {
    // OCR reads the small "≈ 3.11" in several ways; the end is steady.
    send_with_a_line_under(phoenix, captures, "unit", "unit check 5 km", "11 mi")
}

/// Sends a line holding the trigger word and checks it is drawn as a
/// spoiler, its text unread, with the warning under it.
fn send_a_trigger_word(phoenix: &Phoenix, captures: &Path) -> Result {
    let (line, lines) = send_a_line(phoenix, captures, "warning", "warningcheck line")?;
    if let Ok(shown) = stamped_line(&lines, &line) {
        return Err(format!("the line with the trigger word is readable: \"{shown}\""));
    }
    if lines.iter().any(|shown| shown.text.contains("Content warning: warningcheck")) {
        Ok(())
    } else {
        Err("no content warning is shown".into())
    }
}

/// Sends a line holding the blocked word and checks it is not shown.
fn send_a_blocked_word(phoenix: &Phoenix, captures: &Path) -> Result {
    let window = open_the_test_dm(phoenix, captures, "blocked")?;
    send_hidden(window, captures, "blocked", "blockedcheck line")
}

/// The installed folder of the plugin whose manifest has `id`, in the
/// test home the captures are in.
fn installed_plugin(captures: &Path, id: &str) -> Result<std::path::PathBuf> {
    let plugins = captures.parent().ok_or("the captures have no home")?.join("plugins");
    let quoted = format!("\"{id}\"");
    std::fs::read_dir(&plugins)
        .map_err(|error| format!("{}: {error}", plugins.display()))?
        .filter_map(std::result::Result::ok)
        .map(|entry| entry.path())
        .find(|folder| std::fs::read_to_string(folder.join("plugin.json")).is_ok_and(|manifest| manifest.contains(&quoted)))
        .ok_or_else(|| format!("{id} is not installed"))
}

/// Switches the plugin off and waits until the host has turned its tweak
/// off.
/// The text after `prefix` on the log's first line that has it.
fn logged_after(phoenix: &Phoenix, prefix: &str) -> Result<String> {
    phoenix.wait_for_log(prefix, 1, STARTUP)?;
    phoenix
        .log()
        .lines()
        .find_map(|line| line.split_once(prefix).map(|(_, rest)| rest.trim().to_owned()))
        .ok_or_else(|| format!("no line says \"{prefix}\""))
}

/// Whether the test Phoenix's RPC port answers a WebSocket handshake. Only
/// the port its own log names is tried, never another Discord's.
fn rpc_port_answers(port: u16) -> Result<bool> {
    use std::io::{Read, Write};
    let mut stream = std::net::TcpStream::connect(("127.0.0.1", port)).map_err(|error| format!("port {port}: {error}"))?;
    stream.set_read_timeout(Some(Duration::from_secs(5))).map_err(|error| error.to_string())?;
    let request = format!(
        "GET /?v=1 HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nUpgrade: websocket\r\nConnection: Upgrade\r\n\
         Sec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==\r\nSec-WebSocket-Version: 13\r\n\r\n"
    );
    if stream.write_all(request.as_bytes()).is_err() {
        return Ok(false);
    }
    let mut answer = [0u8; 64];
    Ok(matches!(stream.read(&mut answer), Ok(read) if read > 0))
}

/// Whether the test Phoenix's RPC pipe, named in its own log, can be opened.
fn rpc_pipe_opens(name: &str) -> bool {
    std::fs::OpenOptions::new().read(true).write(true).open(format!(r"\\.\pipe\{name}")).is_ok()
}

/// Talks to the test Phoenix's local RPC with NoRPC on, which must keep the
/// port and pipe from answering, then switches it off, after which both
/// must answer again.
fn talk_to_the_rpc(phoenix: &Phoenix, captures: &Path) -> Result {
    let port: u16 = logged_after(phoenix, "Phoenix's local RPC listens on port ")?.parse().map_err(|_| "the RPC port is not a number")?;
    let pipe = logged_after(phoenix, "Phoenix's local RPC pipe is ")?;
    println!("local RPC: port {port}, pipe {pipe}");
    phoenix.wait_for_log("no-rpc is on, as a plugin asked", 1, STARTUP)?;
    if rpc_port_answers(port)? {
        return Err("the RPC port answered with NoRPC on".into());
    }
    phoenix.wait_for_log("kept the local RPC pipe from new clients", 1, Duration::from_secs(30))?;
    thread::sleep(Duration::from_secs(1));
    if rpc_pipe_opens(&pipe) {
        return Err("the RPC pipe opened with NoRPC on".into());
    }
    switch_off(phoenix, captures, "protonncord.no-rpc", "no-rpc is off")?;
    thread::sleep(Duration::from_secs(3));
    if !rpc_port_answers(port)? {
        return Err("the RPC port did not answer once NoRPC was off, so the check proves nothing".into());
    }
    if !rpc_pipe_opens(&pipe) {
        return Err("the RPC pipe did not open once NoRPC was off".into());
    }
    Ok(())
}

fn switch_off(phoenix: &Phoenix, captures: &Path, id: &str, off: &str) -> Result {
    set_enabled(&installed_plugin(captures, id)?, false)?;
    phoenix.wait_for_log(off, 1, Duration::from_secs(30))
}

/// The help shell opens the probe refused so far.
fn help_opens(phoenix: &Phoenix) -> usize {
    phoenix.log().lines().filter(|line| line.contains("shell open refused") && line.contains("support.discord.com")).count()
}

/// Presses F1 with NoF1 on, which must open nothing, then switches the
/// plugin off and presses it again, which must open help.
fn press_f1(phoenix: &Phoenix, captures: &Path) -> Result {
    const VK_F1: usize = 0x70;
    const SCAN_F1: isize = 0x3B;
    let window = screen::wait_for_window(phoenix.pid, STARTUP)?;
    // Phoenix takes keys once it has drawn its window.
    thread::sleep(Duration::from_secs(10));
    screen::press_key(window, VK_F1, SCAN_F1);
    phoenix.wait_for_log("kept F1 from opening help", 1, Duration::from_secs(10))?;
    thread::sleep(Duration::from_secs(3));
    screen::capture(window)?.save(&captures.join("no-f1-on.bmp"));
    if help_opens(phoenix) != 0 {
        return Err("F1 opened help with NoF1 on".into());
    }
    switch_off(phoenix, captures, "protonncord.no-f1", "no-f1 is off")?;
    screen::press_key(window, VK_F1, SCAN_F1);
    let deadline = Instant::now() + Duration::from_secs(15);
    while help_opens(phoenix) == 0 {
        if Instant::now() > deadline {
            return Err("F1 did not open help once NoF1 was off, so the check proves nothing".into());
        }
        thread::sleep(Duration::from_millis(250));
    }
    Ok(())
}

/// What the window shows `name` (for its capture) after a moment.
fn shown(window: HWND, captures: &Path, name: &str) -> Result<Vec<screen::Line>> {
    thread::sleep(Duration::from_secs(2));
    let capture = screen::capture(window)?;
    capture.save(&captures.join(format!("{name}.bmp")));
    screen::read_text(&capture)
}

/// Types the start of a command in the open conversation, checks Phoenix
/// lists it with `listed` in its description, chooses it and sends it with
/// `text` as its first option. Returns what the window shows after.
fn send_a_command(window: HWND, captures: &Path, typed: &str, listed: &str, text: &str) -> Result<Vec<screen::Line>> {
    let name = typed.trim_start_matches('/');
    screen::type_text(window, typed);
    let lines = shown(window, captures, &format!("{name}-listed"))?;
    if !lines.iter().any(|line| line.text.contains(listed)) {
        return Err(format!("Phoenix does not list {typed} while typing it"));
    }
    // Enter chooses it; what is typed next is its first option.
    screen::press_enter(window);
    thread::sleep(Duration::from_secs(1));
    screen::type_text(window, text);
    shown(window, captures, &format!("{name}-typed"))?;
    screen::press_enter(window);
    thread::sleep(Duration::from_secs(8));
    shown(window, captures, &format!("{name}-sent"))
}

/// The seconds since 1970, to tell this run's lines from earlier ones.
fn stamp() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |time| time.as_secs())
}

/// Sends `/reverse` in the @Protonn DM, listed with the built-in commands,
/// and checks its line arrives backwards; then `/wordcount`, whose count is
/// shown in a window of its own with nothing sent.
fn send_more_commands(phoenix: &Phoenix, captures: &Path) -> Result {
    let window = open_the_test_dm(phoenix, captures, "command")?;
    let line = format!("command check {}", stamp());
    let lines = send_a_command(window, captures, "/rever", "backwards", &line)?;
    let backwards: String = line.chars().rev().collect();
    if !lines.iter().any(|shown| shown.text.contains(&backwards)) {
        return Err(format!("\"{backwards}\" is not shown as sent"));
    }
    // A notice: shown in a window of its own, and the message box cleared.
    screen::type_text(window, "/wordc");
    thread::sleep(Duration::from_secs(2));
    screen::press_enter(window);
    thread::sleep(Duration::from_secs(1));
    screen::type_text(window, "one two three");
    thread::sleep(Duration::from_secs(1));
    screen::press_enter(window);
    let text = read_notice(phoenix, captures, "/wordcount", "notice")?;
    if !text.iter().any(|line| line.contains("words, 13")) {
        return Err(format!("the notice reads {text:?}, not the count"));
    }
    if !message_box_empty(window, captures, "notice-after")? {
        return Err("the command is still in the message box after its notice".into());
    }
    Ok(())
}

/// Reads the window's title with Title on, which must end in the plugin's
/// name, then switches the plugin off, after which it ends in Discord.
fn read_the_title(phoenix: &Phoenix, captures: &Path) -> Result {
    let window = screen::wait_for_window(phoenix.pid, STARTUP)?;
    let deadline = Instant::now() + Duration::from_secs(30);
    let mut title = screen::title(window);
    while !(title == "ProtonnCord" || title.ends_with(" - ProtonnCord")) {
        if Instant::now() > deadline {
            return Err(format!("the window title is \"{title}\" with Title on"));
        }
        thread::sleep(Duration::from_millis(250));
        title = screen::title(window);
    }
    println!("title with Title on: {title}");
    switch_off(phoenix, captures, "protonncord.title", "title is off")?;
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        let title = screen::title(window);
        if title == "Discord" || title.ends_with(" - Discord") {
            println!("title with Title off: {title}");
            return Ok(());
        }
        if Instant::now() > deadline {
            return Err(format!("the window title is \"{title}\" with Title off"));
        }
        thread::sleep(Duration::from_millis(250));
    }
}

/// Sends `/googlethat` in the @Protonn DM and checks the search arrives as
/// the text of a link.
fn send_a_search(phoenix: &Phoenix, captures: &Path) -> Result {
    let window = open_the_test_dm(phoenix, captures, "search")?;
    let search = format!("search check {}", stamp());
    let lines = send_a_command(window, captures, "/googlet", "web search", &search)?;
    if !lines.iter().any(|shown| shown.text.contains(&search)) {
        return Err(format!("\"{search}\" is not shown as sent"));
    }
    Ok(())
}

/// Switches MultiVoice off once it has changed the join.
fn switch_off_multi_voice(phoenix: &Phoenix, captures: &Path) -> Result {
    phoenix.wait_for_log("each account can be in a call at once", 1, STARTUP)?;
    switch_off(phoenix, captures, "protonncord.multi-voice", "a join hangs up another account's call again")
}

/// Switches DisableCallIdle off once it has changed the idle call end.
fn switch_off_disable_call_idle(phoenix: &Phoenix, captures: &Path) -> Result {
    phoenix.wait_for_log("an idle DM call now stays", 1, STARTUP)?;
    switch_off(phoenix, captures, "protonncord.disable-call-idle", "an idle DM call ends again")
}

/// Replies to a line from its menu and checks the reply is sent; the
/// plugin logs what it made of the reply.
fn send_a_reply(phoenix: &Phoenix, captures: &Path) -> Result {
    pick_from_a_message_menu(phoenix, captures, "reply", "reply target", "Reply")?;
    let window = screen::find_window(phoenix.pid).ok_or("Phoenix's window is gone")?;
    let (line, lines) = send_another(window, captures, "reply-sent", "reply check")?;
    stamped_line(&lines, &line)?;
    Ok(())
}

/// Repeats a sent line from its menu and checks it shows twice.
fn repeat_a_line(phoenix: &Phoenix, captures: &Path) -> Result {
    let line = pick_from_a_message_menu(phoenix, captures, "repeat", "repeat target", "Repeat")?;
    phoenix.wait_for_log("repeated a message", 1, Duration::from_secs(15))?;
    let window = screen::find_window(phoenix.pid).ok_or("Phoenix's window is gone")?;
    let stamp = line.rsplit(' ').next().unwrap_or_default();
    let lines = shown(window, captures, "repeat-shown")?;
    match lines.iter().filter(|shown| shown.text.contains(stamp)).count() {
        2.. => Ok(()),
        count => Err(format!("\"{line}\" shows {count} times, not twice")),
    }
}

/// Pins a sent line from its menu, then unpins it the same way, so the
/// conversation's pins are as they were.
fn pin_and_unpin(phoenix: &Phoenix, captures: &Path) -> Result {
    let line = pick_from_a_message_menu(phoenix, captures, "pin", "pin target", "Pin or Unpin")?;
    phoenix.wait_for_log("pinned a message", 1, Duration::from_secs(15))?;
    let window = screen::find_window(phoenix.pid).ok_or("Phoenix's window is gone")?;
    thread::sleep(Duration::from_secs(3));
    let stamp = line.rsplit(' ').next().unwrap_or_default();
    pick_on_a_shown_line(window, captures, "unpin", stamp, "Pin or Unpin")?;
    phoenix.wait_for_log("unpinned a message", 1, Duration::from_secs(15))
}

/// Sends a line with `@someone` in it and checks it went out as a mention.
fn mention_someone(phoenix: &Phoenix, captures: &Path) -> Result {
    let (line, lines) = send_a_line(phoenix, captures, "someone", "someone check @someone")?;
    phoenix.wait_for_log("mentioned someone at random", 1, Duration::from_secs(15))?;
    let shown = stamped_line(&lines, &line)?;
    if shown.contains("@someone") {
        return Err(format!("the sent line still reads {shown:?}"));
    }
    println!("Sent as {shown:?}.");
    Ok(())
}

/// Schedules a line for a few seconds on, checks the notice says when, and
/// waits for it to be sent.
fn schedule_a_line(phoenix: &Phoenix, captures: &Path) -> Result {
    const VK_TAB: usize = 0x09;
    const SCAN_TAB: isize = 0x0F;
    let window = open_the_test_dm(phoenix, captures, "schedule")?;
    let message = format!("scheduled check {}", stamp());
    // The command list opens on "/" and drops what is typed while it does.
    screen::type_text(window, "/");
    thread::sleep(Duration::from_secs(2));
    screen::type_text(window, "send-lat");
    let lines = shown(window, captures, "schedule-listed")?;
    if !lines.iter().any(|line| line.text.contains("send-later message")) {
        return Err("Phoenix does not list /send-later while typing it".into());
    }
    screen::press_enter(window);
    thread::sleep(Duration::from_secs(1));
    screen::type_text(window, &format!("message:{message}"));
    thread::sleep(Duration::from_secs(1));
    screen::press_key(window, VK_TAB, SCAN_TAB);
    thread::sleep(Duration::from_secs(1));
    screen::type_text(window, " in:10s");
    shown(window, captures, "schedule-typed")?;
    screen::press_enter(window);
    let notice = read_notice(phoenix, captures, "/send-later", "schedule-notice")?;
    // OCR sometimes splits the notice's first word.
    if !notice.join("").contains("eduled for") {
        return Err(format!("the notice reads {notice:?}, not when the message is sent"));
    }
    phoenix.wait_for_log("sent a scheduled message", 1, Duration::from_secs(40))?;
    thread::sleep(Duration::from_secs(3));
    let lines = shown(window, captures, "schedule-sent")?;
    if !lines.iter().any(|shown| shown.text.contains(&message)) {
        return Err(format!("\"{message}\" is not shown as sent"));
    }
    Ok(())
}

/// Runs a command with no options and returns the text of the window it
/// opens, which it closes.
fn command_window(phoenix: &Phoenix, window: HWND, captures: &Path, typed: &str, title: &str, name: &str) -> Result<String> {
    screen::type_text(window, typed);
    shown(window, captures, &format!("{name}-listed"))?;
    screen::press_enter(window);
    thread::sleep(Duration::from_secs(1));
    screen::press_enter(window);
    let (opened, lines) = plugin_window(phoenix, captures, title, name)?;
    shut(phoenix, opened, title)?;
    Ok(lines.iter().map(|shown| shown.text.as_str()).collect::<Vec<_>>().join(" "))
}

/// Lists the account's friend invites. With none, makes one and revokes
/// them all again; invites the account has of its own are left alone. The
/// plugin's log says what each window showed: OCR misreads the selected
/// text in them.
fn make_and_revoke_a_friend_invite(phoenix: &Phoenix, captures: &Path) -> Result {
    const TITLE: &str = "Friend invites";
    const NONE: &str = "listed your friend invites: 0";
    let window = open_the_test_dm(phoenix, captures, "invites")?;
    command_window(phoenix, window, captures, "/view-friend-inv", TITLE, "invites-before")?;
    phoenix.wait_for_log("listed your friend invites", 1, Duration::from_secs(5))?;
    if !phoenix.log().contains(NONE) {
        println!("The account has friend invites of its own, so none was made or revoked.");
        return Ok(());
    }
    command_window(phoenix, window, captures, "/create-friend-inv", TITLE, "invites-made")?;
    phoenix.wait_for_log("created a friend invite", 1, Duration::from_secs(5))?;
    command_window(phoenix, window, captures, "/revoke-friend-inv", TITLE, "invites-revoked")?;
    phoenix.wait_for_log("revoked friend invites", 1, Duration::from_secs(5))?;
    command_window(phoenix, window, captures, "/view-friend-inv", TITLE, "invites-after")?;
    phoenix.wait_for_log(NONE, 2, Duration::from_secs(5))
}

/// Runs `/track` in the @Protonn DM. With something playing on Spotify its
/// link is sent; otherwise a window says why, which is closed.
fn share_a_track(phoenix: &Phoenix, captures: &Path) -> Result {
    let window = open_the_test_dm(phoenix, captures, "track")?;
    screen::type_text(window, "/trac");
    let lines = shown(window, captures, "track-listed")?;
    if !lines.iter().any(|line| line.text.contains("track")) {
        return Err("Phoenix does not list /track while typing it".into());
    }
    screen::press_enter(window);
    thread::sleep(Duration::from_secs(1));
    screen::press_enter(window);
    let deadline = Instant::now() + Duration::from_secs(20);
    loop {
        let log = phoenix.log();
        if log.contains("sent the track's link") {
            thread::sleep(Duration::from_secs(5));
            let lines = shown(window, captures, "track-sent")?;
            return if lines.iter().any(|line| line.text.contains("open.spotify.com/track")) {
                Ok(())
            } else {
                Err("the track's link is not shown as sent".into())
            };
        }
        if log.contains("nothing is playing on Spotify") || log.contains("no Spotify account is linked") {
            let (opened, lines) = plugin_window(phoenix, captures, "Spotify", "track-window")?;
            shut(phoenix, opened, "Spotify")?;
            let read: Vec<&str> = lines.iter().map(|shown| shown.text.as_str()).collect();
            println!("Nothing to share; the window read {read:?}.");
            return Ok(());
        }
        if Instant::now() > deadline {
            return Err("/track neither sent a link nor said why".into());
        }
        thread::sleep(Duration::from_millis(250));
    }
}

/// Sends the command `SEEDS` gives CustomCommands' table in the @Protonn DM,
/// with its option filled in.
fn send_a_custom_command(phoenix: &Phoenix, captures: &Path) -> Result {
    let window = open_the_test_dm(phoenix, captures, "custom")?;
    phoenix.wait_for_log("protonncord.custom-commands added /customcheck", 1, Duration::from_secs(15))?;
    let stamp = stamp().to_string();
    let lines = send_a_command(window, captures, "/customch", "custom check", &stamp)?;
    let sent = format!("custom check {stamp}");
    if !lines.iter().any(|shown| shown.text.contains(&sent)) {
        return Err(format!("\"{sent}\" is not shown as sent"));
    }
    Ok(())
}

/// The text of the notice window titled `title`, which it closes, once it
/// opens.
fn read_notice(phoenix: &Phoenix, captures: &Path, title: &str, name: &str) -> Result<Vec<String>> {
    let (notice, lines) = plugin_window(phoenix, captures, title, name)?;
    shut(phoenix, notice, title)?;
    Ok(lines.into_iter().map(|line| line.text).collect())
}

/// Creates a tag with `/tags-create`, both options typed in turn, checks
/// its notice, then sends the tag by its own command in the @Protonn DM.
fn create_and_send_a_tag(phoenix: &Phoenix, captures: &Path) -> Result {
    const VK_TAB: usize = 0x09;
    const SCAN_TAB: isize = 0x0F;
    let window = open_the_test_dm(phoenix, captures, "tags")?;
    let message = format!("tag check {}", stamp());
    screen::type_text(window, "/tags-cr");
    let lines = shown(window, captures, "tags-create-listed")?;
    if !lines.iter().any(|line| line.text.contains("tags-create name")) {
        let near: Vec<&str> = lines.iter().filter(|line| line.text.contains("tag")).map(|line| line.text.as_str()).collect();
        return Err(format!("Phoenix does not list /tags-create while typing it: the window shows {near:?}"));
    }
    screen::press_enter(window);
    thread::sleep(Duration::from_secs(1));
    // An option is typed after a space, its name and a colon; Tab ends it.
    screen::type_text(window, "name:tagcheck");
    thread::sleep(Duration::from_secs(1));
    screen::press_key(window, VK_TAB, SCAN_TAB);
    thread::sleep(Duration::from_secs(1));
    screen::type_text(window, &format!(" message:{message}"));
    shown(window, captures, "tags-create-typed")?;
    screen::press_enter(window);
    let notice = read_notice(phoenix, captures, "/tags-create", "tags-created")?;
    if !notice.iter().any(|line| line.contains("Saved the tag tagcheck")) {
        return Err(format!("the notice reads {notice:?}, not that the tag was saved"));
    }
    phoenix.wait_for_log("added /tags-create, /tags-list, /tags-preview, /tags-delete, /tagcheck", 1, Duration::from_secs(10))?;
    screen::type_text(window, "/tagch");
    let lines = shown(window, captures, "tagcheck-listed")?;
    if !lines.iter().any(|line| line.text.contains("tagcheck")) {
        return Err("Phoenix does not list /tagcheck while typing it".into());
    }
    screen::press_enter(window);
    thread::sleep(Duration::from_secs(1));
    screen::press_enter(window);
    thread::sleep(Duration::from_secs(8));
    let lines = shown(window, captures, "tagcheck-sent")?;
    if !lines.iter().any(|shown| shown.text.contains(&message)) {
        return Err(format!("\"{message}\" is not shown as sent"));
    }
    Ok(())
}

/// The shell opens of the trust check's link the probe refused so far. The
/// probe logs the host and the last part of the path.
fn link_opens(phoenix: &Phoenix) -> usize {
    phoenix
        .log()
        .lines()
        .filter(|line| line.contains("shell open refused") && line.contains("https://example.org") && line.contains(TRUST_PAGE))
        .count()
}

const TRUST_PAGE: &str = "protonncord-trust-check";

/// Sends a masked link in the @Protonn DM and clicks it with AlwaysTrust
/// on, which must open it at once, then switches the plugin off and clicks
/// it again, which must ask first ("Leaving Discord") and open nothing.
fn click_a_masked_link(phoenix: &Phoenix, captures: &Path) -> Result {
    const VK_ESCAPE: usize = 0x1B;
    const SCAN_ESCAPE: isize = 0x01;
    let window = open_the_test_dm(phoenix, captures, "trust")?;
    let stamp = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |time| time.as_secs());
    screen::type_text(window, &format!("[trust check {stamp}](https://example.org/{TRUST_PAGE})"));
    thread::sleep(Duration::from_secs(1));
    screen::press_enter(window);
    thread::sleep(Duration::from_secs(12));
    // Other lines may arrive in the conversation and move the link, so it
    // is found again before each click.
    let click_the_link = |name: &str| -> Result {
        let capture = screen::capture(window)?;
        capture.save(&captures.join(format!("trust-{name}.bmp")));
        let lines = screen::read_text(&capture)?;
        let link = lines
            .iter()
            .filter(|line| line.text.contains(&stamp.to_string()) && !line.text.contains(TRUST_PAGE))
            .max_by_key(|line| line.y)
            .ok_or("the sent link is not shown")?;
        let (x, y) = link.center();
        screen::click(window, x, y);
        Ok(())
    };
    click_the_link("sent")?;
    phoenix.wait_for_log("trusted a link to a website without asking", 1, Duration::from_secs(10))?;
    let deadline = Instant::now() + Duration::from_secs(10);
    while link_opens(phoenix) == 0 {
        if Instant::now() > deadline {
            return Err("the link did not open with AlwaysTrust on".into());
        }
        thread::sleep(Duration::from_millis(250));
    }
    screen::capture(window)?.save(&captures.join("trust-on.bmp"));
    switch_off(phoenix, captures, "protonncord.always-trust", "always-trust is off")?;
    click_the_link("before-off")?;
    thread::sleep(Duration::from_secs(4));
    let capture = screen::capture(window)?;
    capture.save(&captures.join("trust-off.bmp"));
    let asks = screen::read_text(&capture)?.iter().any(|line| line.text.contains("Leaving Discord"));
    // Closes the dialog without trusting the site.
    screen::press_key(window, VK_ESCAPE, SCAN_ESCAPE);
    if link_opens(phoenix) != 1 {
        return Err("the link opened without asking once AlwaysTrust was off".into());
    }
    if !asks {
        return Err("Phoenix did not ask before opening the link once AlwaysTrust was off, so the check proves nothing".into());
    }
    Ok(())
}

const MIDDLE_PAGE: &str = "protonncord-middle-click-check";

fn middle_opens(phoenix: &Phoenix) -> usize {
    phoenix
        .log()
        .lines()
        .filter(|line| line.contains("shell open refused") && line.contains("https://example.org") && line.contains(MIDDLE_PAGE))
        .count()
}

/// Sends a link in the @Protonn DM and middle-clicks it with
/// MiddleClickTweaks on, which must open nothing, then switches the plugin
/// off and middle-clicks it again, which must open it (refused by the
/// probe).
fn middle_click_a_link(phoenix: &Phoenix, captures: &Path) -> Result {
    let window = open_the_test_dm(phoenix, captures, "middle")?;
    let stamp = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |time| time.as_secs());
    screen::type_text(window, &format!("https://example.org/{MIDDLE_PAGE}-{stamp}"));
    thread::sleep(Duration::from_secs(1));
    screen::press_enter(window);
    thread::sleep(Duration::from_secs(12));
    // Other lines may arrive in the conversation and move the link, so it
    // is found again before each click.
    let middle_click = |name: &str| -> Result {
        // An underlined, hovered link does not read, so the pointer moves
        // to the title bar first.
        screen::hover(window, screen::capture(window)?.width / 2, 20);
        thread::sleep(Duration::from_secs(1));
        let capture = screen::capture(window)?;
        capture.save(&captures.join(format!("middle-{name}.bmp")));
        let lines = screen::read_text(&capture)?;
        let link = lines
            .iter()
            .filter(|line| line.text.contains(&stamp.to_string()))
            .max_by_key(|line| line.y)
            .ok_or("the sent link is not shown")?;
        let (x, y) = link.center();
        screen::middle_click(window, x, y);
        Ok(())
    };
    middle_click("on")?;
    phoenix.wait_for_log("kept a middle click from opening a link", 1, Duration::from_secs(10))?;
    thread::sleep(Duration::from_secs(2));
    if middle_opens(phoenix) != 0 {
        return Err("the link opened on a middle click with MiddleClickTweaks on".into());
    }
    switch_off(phoenix, captures, "protonncord.middle-click-tweaks", "no-middle-click-open is off")?;
    middle_click("off")?;
    let deadline = Instant::now() + Duration::from_secs(10);
    while middle_opens(phoenix) == 0 {
        if Instant::now() > deadline {
            return Err("the link did not open on a middle click once MiddleClickTweaks was off, so the check proves nothing".into());
        }
        thread::sleep(Duration::from_millis(250));
    }
    Ok(())
}

/// A song on Spotify, for the media checks.
const SONG: &str = "https://open.spotify.com/track/4cOdK2wGLETKBW3PvgPWqT";

/// The opens of [`SONG`] the probe refused so far: in Spotify's app, or
/// in the browser.
fn song_opens(phoenix: &Phoenix, in_the_app: bool) -> usize {
    let target = if in_the_app { "spotify://track (1 path segments" } else { "https://open.spotify.com (2 path segments" };
    let id = SONG.rsplit('/').next().unwrap_or(SONG);
    phoenix
        .log()
        .lines()
        .filter(|line| line.contains("shell open refused") && line.contains(target) && line.contains(id))
        .count()
}

/// Sends a Spotify link in the @Protonn DM and clicks it with OpenInApp
/// on, which must open it as a link to Spotify's app (refused by the
/// probe), then switches the plugin off and clicks it again, which must
/// open the web page.
fn open_a_song_in_its_app(phoenix: &Phoenix, captures: &Path) -> Result {
    let window = open_the_test_dm(phoenix, captures, "app")?;
    let stamp = stamp();
    screen::type_text(window, &format!("{SONG}?check={stamp}"));
    thread::sleep(Duration::from_secs(1));
    screen::press_enter(window);
    thread::sleep(Duration::from_secs(12));
    // Other lines may arrive in the conversation and move the link, so it
    // is found again before each click.
    let click_the_link = |name: &str| -> Result {
        // An underlined, hovered link does not read, so the pointer moves
        // to the title bar first.
        screen::hover(window, screen::capture(window)?.width / 2, 20);
        thread::sleep(Duration::from_secs(1));
        let (_, lines) = at_present(window, captures, &format!("app-{name}"))?;
        let link = lines
            .iter()
            .filter(|line| line.text.contains(&stamp.to_string()))
            .max_by_key(|line| line.y)
            .ok_or("the sent link is not shown")?;
        let (x, y) = link.center();
        screen::click(window, x, y);
        Ok(())
    };
    let wait_for = |in_the_app: bool, what: &str| -> Result {
        let deadline = Instant::now() + Duration::from_secs(10);
        while song_opens(phoenix, in_the_app) == 0 {
            if Instant::now() > deadline {
                return Err(what.into());
            }
            thread::sleep(Duration::from_millis(250));
        }
        Ok(())
    };
    click_the_link("on")?;
    wait_for(true, "the song did not open in Spotify's app with OpenInApp on")?;
    if song_opens(phoenix, false) != 0 {
        return Err("the song also opened in the browser with OpenInApp on".into());
    }
    switch_off(phoenix, captures, "protonncord.open-in-app", "open-in-app is off")?;
    click_the_link("off")?;
    wait_for(false, "the song did not open in the browser once OpenInApp was off, so the check proves nothing")?;
    if song_opens(phoenix, true) != 1 {
        return Err("the song opened in Spotify's app again once OpenInApp was off".into());
    }
    Ok(())
}

/// Sends a Spotify link in the @Protonn DM and reads, under it, the song's
/// title and its links on other services.
fn send_a_song_link(phoenix: &Phoenix, captures: &Path) -> Result {
    let window = open_the_test_dm(phoenix, captures, "song")?;
    let stamp = stamp();
    screen::type_text(window, &format!("{SONG} {stamp}"));
    thread::sleep(Duration::from_secs(1));
    screen::press_enter(window);
    phoenix.wait_for_log("SongLink: found the song on", 1, Duration::from_secs(40))?;
    thread::sleep(Duration::from_secs(5));
    screen::hover(window, screen::capture(window)?.width / 2, 20);
    thread::sleep(Duration::from_secs(1));
    let (_, lines) = at_present(window, captures, "song-sent")?;
    let under: Vec<&str> = below(&lines, &stamp.to_string())?.iter().take(6).map(|line| line.text.as_str()).collect();
    println!("SongLink: under the link: {under:?}");
    if !under.iter().any(|line| line.contains("Never Gonna Give You Up")) {
        return Err(format!("the song's title is not under the link, which reads {under:?}; see song-sent.bmp"));
    }
    if !under.iter().any(|line| line.contains("Deezer") && line.contains("TIDAL")) {
        return Err(format!("the other services are not under the link, which reads {under:?}; see song-sent.bmp"));
    }
    Ok(())
}

/// An image of 800 by 600 pixels, larger than chat draws it: red, with
/// white text. (Discord stopped embedding the Wikimedia picture used before.)
const LARGE_IMAGE: &str = "https://placehold.co/800x600/e02020/ffffff.png";

/// Sends a link to an image larger than chat draws it, waits for the host
/// to say Phoenix asked for it whole, and checks it is drawn.
fn send_a_large_image(phoenix: &Phoenix, captures: &Path) -> Result {
    let window = open_the_test_dm(phoenix, captures, "quality")?;
    let (line, _) = send_another(window, captures, "quality", &format!("image quality check {LARGE_IMAGE}"))?;
    phoenix.wait_for_log("image-quality: an embedded image of 800 by 600 is asked for whole", 1, Duration::from_secs(40))?;
    thread::sleep(Duration::from_secs(5));
    let stamp = line.rsplit(' ').next().unwrap_or_default();
    let (capture, lines) = at_present(window, captures, "quality-shown")?;
    let sent = lines
        .iter()
        .filter(|shown| shown.text.contains(stamp))
        .max_by_key(|shown| shown.y)
        .ok_or("the sent line is not shown; see quality-shown.bmp")?;
    // The picture's red.
    let (left, top) = (sent.x, sent.bottom + 4);
    let coloured = pixels_where(&capture, (left, top, (left + 500).min(capture.width), (top + 400).min(capture.height)), |[r, g, b]| {
        let (high, low) = (r.max(g).max(b), r.min(g).min(b));
        high > 150 && high - low > 90
    });
    println!("FixImagesQuality: {coloured} brightly coloured pixels under the line.");
    if coloured < 2000 {
        return Err(format!("the image is not drawn under the sent line ({coloured} coloured pixels); see quality-shown.bmp"));
    }
    Ok(())
}

/// The first video on YouTube, which plays embedded.
const VIDEO: &str = "https://www.youtube.com/watch?v=jNQXAC9IVRw";

/// Sends a YouTube link, plays its embed, and reads on the player that the
/// host's script ran there.
fn play_a_youtube_embed(phoenix: &Phoenix, captures: &Path) -> Result {
    let window = open_the_test_dm(phoenix, captures, "youtube")?;
    let (line, _) = send_another(window, captures, "youtube", &format!("youtube check {VIDEO}"))?;
    thread::sleep(Duration::from_secs(5));
    let stamp = line.rsplit(' ').next().unwrap_or_default();
    screen::hover(window, screen::capture(window)?.width / 2, 20);
    thread::sleep(Duration::from_secs(1));
    let (capture, lines) = at_present(window, captures, "youtube-embed")?;
    let under = below(&lines, stamp)?;
    println!("YoutubeAdblock: under the link: {:?}", under.iter().take(6).map(|line| line.text.as_str()).collect::<Vec<_>>());
    let title = under
        .iter()
        .find(|line| line.text.contains("Me at the zoo"))
        .ok_or("the embed's title is not under the link; see youtube-embed.bmp")?;
    // The thumbnail is under the title, its play button in the middle.
    let (x, y) = (title.x + 200, (title.bottom + 115).min(capture.height - 80));
    screen::click(window, x, y);
    phoenix.wait_for_log("youtube-adblock: added the ad blocker to an embed's player", 1, Duration::from_secs(20))?;
    let deadline = Instant::now() + Duration::from_secs(30);
    loop {
        thread::sleep(Duration::from_secs(3));
        let capture = screen::capture(window)?;
        capture.save(&captures.join("youtube-playing.bmp"));
        let lines = screen::read_text(&capture)?;
        // The note may wrap after "YouTube".
        if lines.iter().any(|line| squeezed(&line.text).contains("protonncordyoutube")) {
            println!("YoutubeAdblock: the player reads that the script ran.");
            break;
        }
        if Instant::now() > deadline {
            return Err("the player does not show that the script ran; see youtube-playing.bmp".into());
        }
    }
    // Stop the video: the Escape key leaves the player as it is, so the
    // conversation is left instead.
    screen::press_escape(window);
    Ok(())
}

/// What a plugin's check sets up in its home before Phoenix starts, beside
/// the options `SEEDS` saves: themes to choose from.
const PREPARE: &[(&str, fn(&Path) -> Result)] = &[
    // Edits as the plugin kept them before its page did: the probe's game
    // shown as Listening, under another name.
    ("rpc-editor", |home| {
        const EDITS: &str = r#"{"apps":[{"app":"Probe Game","type":"Listening","name":"Edited Game","details":"Edited :name:"}]}"#;
        let folder = home.join("data").join("protonncord.rpc-editor");
        std::fs::create_dir_all(&folder).map_err(|error| error.to_string())?;
        std::fs::write(folder.join("edits.json"), EDITS).map_err(|error| error.to_string())
    }),
    ("quick-theme-switcher", |home| {
        let folder = home.join("themes").join("check-green");
        std::fs::create_dir_all(&folder).map_err(|error| error.to_string())?;
        std::fs::write(folder.join("theme.json"), CHECK_GREEN).map_err(|error| error.to_string())
    }),
    ("custom-sounds", |home| {
        let folder = home.join("data").join("protonncord.custom-sounds");
        std::fs::create_dir_all(folder.join("sounds")).map_err(|error| error.to_string())?;
        std::fs::write(folder.join("sounds").join("message1.wav"), silent_wav(300)).map_err(|error| error.to_string())?;
        std::fs::write(folder.join("sounds.json"), r#"{"message1":"check-tone.wav"}"#).map_err(|error| error.to_string())
    }),
];

/// A WAV file of `millis` of silence: 16-bit mono at 22050 Hz.
fn silent_wav(millis: u32) -> Vec<u8> {
    const RATE: u32 = 22050;
    let data = RATE * millis / 1000 * 2;
    let mut bytes = Vec::with_capacity(44 + data as usize);
    bytes.extend_from_slice(b"RIFF");
    bytes.extend_from_slice(&(36 + data).to_le_bytes());
    bytes.extend_from_slice(b"WAVEfmt ");
    bytes.extend_from_slice(&16u32.to_le_bytes());
    bytes.extend_from_slice(&1u16.to_le_bytes());
    bytes.extend_from_slice(&1u16.to_le_bytes());
    bytes.extend_from_slice(&RATE.to_le_bytes());
    bytes.extend_from_slice(&(RATE * 2).to_le_bytes());
    bytes.extend_from_slice(&2u16.to_le_bytes());
    bytes.extend_from_slice(&16u16.to_le_bytes());
    bytes.extend_from_slice(b"data");
    bytes.extend_from_slice(&data.to_le_bytes());
    bytes.resize(44 + data as usize, 0);
    bytes
}

/// A theme whose surfaces are green.
const CHECK_GREEN: &str = r##"{ "name": "Check Green", "colors": {
  "background-base-lowest": "#003300", "background-base-lower": "#004400", "background-base-low": "#005500",
  "background-surface-high": "#006600", "background-surface-higher": "#007700", "background-surface-highest": "#008800" } }"##;

/// The share of the window drawn in a dark green, as the Forest colour or
/// the green theme paints the surfaces.
fn green_share(capture: &screen::Capture) -> f64 {
    let mut green = 0u32;
    let mut all = 0u32;
    for y in (0..capture.height).step_by(4) {
        for x in (0..capture.width).step_by(4) {
            let [r, g, b] = capture.pixel(x, y);
            all += 1;
            green += u32::from(g > r.saturating_add(6) && g > b.saturating_add(4) && g < 160);
        }
    }
    f64::from(green) / f64::from(all.max(1))
}

/// Waits up to 20 seconds for `test` to accept the window, saving each
/// capture under `name`.
fn capture_until(window: HWND, captures: &Path, name: &str, test: impl Fn(&screen::Capture) -> bool) -> Result<screen::Capture> {
    let deadline = Instant::now() + Duration::from_secs(20);
    loop {
        let capture = screen::capture(window)?;
        capture.save(&captures.join(format!("{name}.bmp")));
        if test(&capture) {
            return Ok(capture);
        }
        if Instant::now() > deadline {
            return Err(format!("timed out waiting for {name}; see {}", captures.join(format!("{name}.bmp")).display()));
        }
        thread::sleep(Duration::from_millis(500));
    }
}

/// ClientTheme with the Forest colour saved: the window's surfaces turn
/// dark green, over the account's gradient client theme.
fn tinted_green(phoenix: &Phoenix, captures: &Path) -> Result {
    let window = screen::wait_for_window(phoenix.pid, Duration::from_secs(45))?;
    screen::send_to_back(window);
    let capture = capture_until(window, captures, "client-theme", |capture| green_share(capture) > 0.5)?;
    println!("ClientTheme tinted {:.0}% of the window green.", green_share(&capture) * 100.0);
    Ok(())
}

/// FontLoader with fonts saved: keeps a capture of the window drawn in
/// them, for looking at.
fn capture_the_fonts(phoenix: &Phoenix, captures: &Path) -> Result {
    let window = screen::wait_for_window(phoenix.pid, Duration::from_secs(45))?;
    screen::send_to_back(window);
    thread::sleep(Duration::from_secs(5));
    screen::capture(window)?.save(&captures.join("fonts.bmp"));
    Ok(())
}

/// Opens QuickThemeSwitcher's menu in the @Protonn DM, without typing,
/// chooses the green theme from it, then Discord's colours.
fn switch_themes_from_the_composer(phoenix: &Phoenix, captures: &Path) -> Result {
    let window = open_the_test_dm(phoenix, captures, "switcher")?;
    let opened = screen::capture(window)?;
    let (field, x) = crate::live::lock(&opened)?;
    let choose = |row: &str, name: &str| -> Result {
        screen::click(window, x, field.center().1);
        let deadline = Instant::now() + Duration::from_secs(15);
        loop {
            thread::sleep(Duration::from_secs(1));
            let capture = screen::capture(window)?;
            capture.save(&captures.join(format!("{name}.bmp")));
            let lines = screen::read_text(&capture)?;
            // The row's name can be elsewhere too, as the Discord DM is:
            // the row is the one with a button beside it.
            let button = lines.iter().filter(|line| line.text == row).find_map(|title| {
                lines
                    .iter()
                    .filter(|line| matches!(line.text.as_str(), "Use" | "In use") && (line.center().1 - title.center().1).abs() < 30)
                    .max_by_key(|line| line.x)
            });
            let close = lines.iter().find(|line| line.text == "Close");
            if let (Some(button), Some(close)) = (button, close) {
                let (bx, by) = button.center();
                screen::click(window, bx, by);
                thread::sleep(Duration::from_secs(2));
                let (cx, cy) = close.center();
                screen::click(window, cx, cy);
                thread::sleep(Duration::from_secs(1));
                return Ok(());
            }
            if Instant::now() > deadline {
                let shown: Vec<&str> = lines.iter().map(|line| line.text.as_str()).collect();
                return Err(format!("the Themes menu has no {row} row with a Use button: it reads {shown:?}"));
            }
        }
    };
    choose("Check Green", "switcher-menu")?;
    let capture = capture_until(window, captures, "switcher-green", |capture| green_share(capture) > 0.3)?;
    println!("Choosing Check Green from the menu turned {:.0}% of the window green.", green_share(&capture) * 100.0);
    choose("Discord", "switcher-menu-back")?;
    capture_until(window, captures, "switcher-back", |capture| green_share(capture) < 0.05)?;
    println!("Choosing Discord from the menu took the green away.");
    Ok(())
}

/// Sends a line in the @Protonn DM, which the requests check stops, and
/// checks that Phoenix says it could not be delivered.
fn send_in_the_test_dm(phoenix: &Phoenix, captures: &Path) -> Result {
    let (_, lines) = send_a_line(phoenix, captures, "send", "stopped request check")?;
    // Phoenix's own notice that a send failed; a message that arrived
    // would show none.
    if !lines.iter().any(|line| line.text.contains("could not be delivered")) {
        return Err("Phoenix does not say the stopped message could not be delivered".into());
    }
    Ok(())
}

/// Sends `text` and a stamp in the @Protonn DM, and returns the stamped
/// text and what the window shows once it has been sent.
pub(crate) fn send_a_line(phoenix: &Phoenix, captures: &Path, name: &str, text: &str) -> Result<(String, Vec<screen::Line>)> {
    let window = open_the_test_dm(phoenix, captures, name)?;
    send_another(window, captures, name, text)
}

/// Sends `text` and a stamp in the @Protonn DM that is open in `window`
/// already, as [`send_a_line`] does: its message box is clicked, by its
/// placeholder, and must show that placeholder once cleared.
pub(crate) fn send_in_the_open_dm(window: HWND, captures: &Path, name: &str, text: &str) -> Result<(String, Vec<screen::Line>)> {
    let (field, _) = crate::live::lock(&screen::capture(window)?)?;
    let (x, y) = field.center();
    screen::click(window, x, y);
    thread::sleep(Duration::from_secs(1));
    if !message_box_empty(window, captures, &format!("{name}-cleared"))? {
        return Err(format!("the open conversation is not @{}; nothing was typed", crate::live::CONVERSATION));
    }
    send_another(window, captures, name, text)
}

/// Sends `text` and a stamp in the conversation already open in `window`,
/// whose message box has the focus, as [`send_a_line`] does.
fn send_another(window: HWND, captures: &Path, name: &str, text: &str) -> Result<(String, Vec<screen::Line>)> {
    let stamp = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |time| time.as_secs());
    let line = format!("{text} {stamp}");
    screen::type_text(window, &line);
    thread::sleep(Duration::from_secs(1));
    screen::press_enter(window);
    thread::sleep(Duration::from_secs(12));
    let capture = screen::capture(window)?;
    capture.save(&captures.join(format!("{name}-sent.bmp")));
    Ok((line, screen::read_text(&capture)?))
}

/// The lines shown below the one that reads `text`, nearest first.
fn below<'a>(lines: &'a [screen::Line], text: &str) -> Result<Vec<&'a screen::Line>> {
    let sent = lines
        .iter()
        .filter(|line| line.text.contains(text))
        .max_by_key(|line| line.y)
        .ok_or_else(|| format!("the sent line \"{text}\" is not shown"))?;
    let mut after: Vec<&screen::Line> = lines.iter().filter(|line| line.y > sent.y && line.x >= sent.x - 40).collect();
    after.sort_by_key(|line| line.y);
    Ok(after)
}

/// `text` with the letters OCR reads for digits put back: an S for a 5, an
/// O for a 0, an l or I for a 1.
fn as_digits(text: &str) -> String {
    text.chars()
        .map(|c| match c {
            'S' | 's' => '5',
            'O' | 'o' => '0',
            'l' | 'I' | '|' => '1',
            c => c,
        })
        .collect()
}

/// Sends two sentences in lower case and checks that both start with a
/// capital once sent.
fn send_in_lower_case(phoenix: &Phoenix, captures: &Path) -> Result {
    let (line, lines) = send_a_line(phoenix, captures, "upper", "upper case check. second sentence")?;
    let expected = format!("Upper case check. Second sentence {}", line.rsplit(' ').next().unwrap_or_default());
    if lines.iter().any(|shown| shown.text.contains(&expected)) {
        return Ok(());
    }
    let near: Vec<&str> = lines.iter().filter(|shown| shown.text.to_lowercase().contains("case check")).map(|shown| shown.text.as_str()).collect();
    Err(format!("the sent line is not \"{expected}\": the window shows {near:?}"))
}

/// Sends a line and checks it arrives backwards.
fn send_backwards(phoenix: &Phoenix, captures: &Path) -> Result {
    let (line, lines) = send_a_line(phoenix, captures, "reverse", "reverse check")?;
    let expected: String = line.chars().rev().collect();
    if lines.iter().any(|shown| shown.text.contains(&expected)) {
        return Ok(());
    }
    let near: Vec<&str> = lines.iter().filter(|shown| shown.text.contains("kcehc")).map(|shown| shown.text.as_str()).collect();
    Err(format!("the sent line is not \"{expected}\": the window shows {near:?}"))
}

/// The shown line that holds `line`'s stamp, the last word of it.
fn stamped_line<'a>(lines: &'a [screen::Line], line: &str) -> Result<&'a str> {
    let stamp = line.rsplit(' ').next().unwrap_or_default();
    lines
        .iter()
        .filter(|shown| shown.text.contains(stamp))
        .max_by_key(|shown| shown.y)
        .map(|shown| shown.text.as_str())
        .ok_or_else(|| format!("\"{line}\" is not shown as sent"))
}

/// Sends a line missing an apostrophe and checks PolishWording put it in.
fn send_without_apostrophes(phoenix: &Phoenix, captures: &Path) -> Result {
    let (line, lines) = send_a_line(phoenix, captures, "polish", "polish check dont stop")?;
    let shown = stamped_line(&lines, &line)?;
    // OCR may read the apostrophe as either quote.
    let fixed = ["don't stop", "don’t stop", "don‘t stop", "don`t stop"].iter().any(|fixed| shown.contains(fixed));
    if fixed { Ok(()) } else { Err(format!("the sent line reads \"{shown}\", without the apostrophe")) }
}

/// Asks Agents a question with Claude Code, as the plugin does by default,
/// and checks its answer was sent after the question; then asks again with
/// `/claude`, whose answer shows in a window and is not sent.
fn ask_for_an_answer(phoenix: &Phoenix, captures: &Path) -> Result {
    let window = open_the_test_dm(phoenix, captures, "grok")?;
    // Claude Code has been run once already, to list its models.
    let before = phoenix.log().matches("ran claude:").count();
    // The answer is a word the question does not have, so only an answer shows it.
    let (line, _) = send_another(window, captures, "grok", "@claude which yellow fruit do monkeys love, one word")?;
    let deadline = Instant::now() + Duration::from_secs(150);
    let mut eyes_seen = false;
    while phoenix.log().matches("ran claude:").count() == before {
        if Instant::now() > deadline {
            return Err("Claude Code was never run".into());
        }
        // The question shows 👀 while Claude Code works.
        if !eyes_seen && phoenix.log().contains("asked Phoenix to add a reaction") {
            eyes_seen = true;
            thread::sleep(Duration::from_secs(1));
            screen::capture(window)?.save(&captures.join("grok-eyes.bmp"));
        }
        thread::sleep(Duration::from_secs(1));
    }
    // The answer is posted once Claude Code has answered.
    thread::sleep(Duration::from_secs(8));
    let log = phoenix.log();
    let added = log.find("asked Phoenix to add a reaction").ok_or("the question was not given its 👀")?;
    if !log[added..].contains("asked Phoenix to remove a reaction") {
        return Err("the question's 👀 was not taken off once it was answered".into());
    }
    let capture = screen::capture(window)?;
    capture.save(&captures.join("grok-answered.bmp"));
    let lines = screen::read_text(&capture)?;
    // Found by its words, not its stamp: in a DM of stamped lines the answer
    // may copy the stamp too.
    let asked = lines
        .iter()
        .filter(|shown| shown.text.contains("monkeys love"))
        .map(|shown| shown.y)
        .max()
        .ok_or_else(|| format!("\"{line}\" is not shown as sent"))?;
    let below: Vec<&str> = lines.iter().filter(|shown| shown.y > asked).map(|shown| shown.text.as_str()).collect();
    if !below.iter().any(|text| text.to_lowercase().contains("banana")) {
        return Err(format!("no answer under the question; below it: {below:?}"));
    }
    // Asked privately, the answer is for the user alone: in chat as a
    // message only this client has, with nothing sent. It shows first as
    // working on it, and the answer is that message changed, so finding
    // the answer there shows both. The question has a word the first has
    // not.
    let before = phoenix.log().matches("ran claude:").count();
    send_a_command(window, captures, "/claude", "privately", "which yellow fruit do baboons love, one word")?;
    let deadline = Instant::now() + Duration::from_secs(150);
    while phoenix.log().matches("ran claude:").count() == before {
        if Instant::now() > deadline {
            return Err("/claude never ran Claude Code".into());
        }
        thread::sleep(Duration::from_secs(1));
    }
    let deadline = Instant::now() + Duration::from_secs(20);
    let after = loop {
        let lines = shown(window, captures, "grok-private-chat")?;
        let answered = lines.iter().any(|shown| shown.text.to_lowercase().contains("banana"));
        let alone = lines.iter().any(|shown| shown.text.to_lowercase().contains("only you can see"));
        if answered && alone {
            break lines;
        }
        if Instant::now() > deadline {
            let read: Vec<&str> = lines.iter().map(|shown| shown.text.as_str()).collect();
            return Err(format!("/claude's answer is not shown to the user alone in chat; chat reads {read:?}"));
        }
        thread::sleep(Duration::from_secs(1));
    };
    if phoenix.log().contains("Phoenix did not take a local") {
        return Err("Phoenix refused one of the local messages; see the log".into());
    }
    // The request shows once, quoted at the top of the answer: sent, it
    // would show twice.
    if after.iter().filter(|shown| shown.text.contains("baboons")).count() > 1 {
        return Err("/claude's request was sent to the conversation".into());
    }
    if phoenix.log().contains("local messages were dropped") {
        return Err("the local messages were never shown; see the log".into());
    }
    // Dismiss takes it away, as it does an app's answer.
    let line = after.iter().rev().find(|shown| shown.text.contains("Dismiss")).ok_or("the private answer has no Dismiss")?;
    let before: usize = line.text.find("Dismiss").map_or(0, |at| line.text[..at].chars().count());
    let fraction = (before as f64 + 3.0) / line.text.chars().count().max(1) as f64;
    screen::click(window, line.x + (f64::from(line.right - line.x) * fraction) as i32, (line.y + line.bottom) / 2);
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        let lines = shown(window, captures, "grok-private-dismissed")?;
        if !lines.iter().any(|shown| shown.text.contains("baboons")) {
            break;
        }
        if Instant::now() > deadline {
            return Err("Dismiss left the private answer; see grok-private-dismissed.bmp".into());
        }
    }
    // Its Discord tools reach past this conversation, through the plugin.
    use_the_discord_tools(phoenix, window, captures, "claude")?;
    // The Grok CLI is given them in a folder of its own's config, and
    // Codex in settings on its command line.
    use_the_discord_tools(phoenix, window, captures, "grok")?;
    use_the_discord_tools(phoenix, window, captures, "codex")?;
    // The page: each keyword has its own model, and a question asked
    // there is answered there by its keyword's own backend, unsent.
    let ui = crate::e2e::Ui { window, captures: captures.to_path_buf(), phoenix };
    crate::e2e::plugin_page(phoenix, window, captures, "Agents", |text| text == "Keywords", "grok-page")?;
    let model = ui.beside("Model", "grok-model")?;
    if !model.text.to_lowercase().contains("usual") {
        return Err(format!("@claude's model reads \"{}\", not its usual one; see grok-model.bmp", model.text));
    }
    // The newest is listed whichever Claude Code is on this PC, and it
    // answers below, once @claude may act.
    ui.choose("Model", "", "claude-opus-5-6", "grok-newest")?;
    ask_on_the_page(&ui, "grok", "grok-tried")?;
    if !phoenix.log().contains("ran grok:") {
        return Err("the page's question was not asked of the Grok CLI".into());
    }
    // The Grok CLI was asked in a file of the plugin's, the conversation in
    // it: gone once it answered.
    let folder = phoenix.home.join("data").join("protonncord.agents");
    let left: Vec<String> = std::fs::read_dir(&folder)
        .map_err(|error| format!("Agents' folder {} cannot be read: {error}", folder.display()))?
        .filter_map(|entry| entry.ok()?.file_name().into_string().ok())
        .filter(|name| name.starts_with("question-") || name.starts_with("image-"))
        .collect();
    if !left.is_empty() {
        return Err(format!("what the Grok CLI was asked is still on the disk: {left:?}"));
    }
    // Each keyword says what its Discord tools may do: @claude, which does
    // not act, reads.
    ui.scroll_to("Keywords", false, "grok-top")?;
    ui.scroll_to("In Discord", true, "grok-discord")?;
    let discord = ui.beside("In Discord", "grok-discord")?;
    if discord.text.trim() != "Read" {
        return Err(format!("@claude's In Discord reads \"{}\", not Read; see grok-discord.bmp", discord.text));
    }
    // Let @claude act, the first keyword's switch: its MCP servers show
    // under it, and with none switched on it answers with a shell and
    // nothing of the user's.
    ui.scroll_to("Let it act", true, "grok-act")?;
    ui.toggle("Let it act", "grok-act")?;
    let deadline = Instant::now() + Duration::from_secs(90);
    loop {
        let (capture, lines) = ui.read("grok-servers")?;
        // The keyword's MCP server row: a dropdown, a switch for its one
        // server, or why there are none. The act switch's description
        // names MCP servers too, but does not start with them.
        let row = lines.iter().find(|line| {
            let text = line.text.trim().to_lowercase();
            text.starts_with("mcp server") || text.starts_with("claude code has")
        });
        let finding = lines.iter().any(|line| line.text.to_lowercase().contains("finding them"));
        if let Some(row) = row
            && !finding
        {
            println!("Agents' page: @claude's MCP servers: {}", row.text);
            break;
        }
        if Instant::now() > deadline {
            return Err(ui.failure("@claude's MCP servers were never listed", "grok-servers", &lines));
        }
        let (x, y) = (capture.width / 2 + 100, capture.height / 2);
        screen::hover(window, x, y);
        screen::scroll(window, x, y, -3);
        thread::sleep(Duration::from_secs(2));
    }
    let heading = ask_on_the_page(&ui, "claude", "grok-acted")?;
    if !heading.replace(['-', ' ', '.'], "").contains("opus56") {
        return Err(format!("the page says \"{heading}\", not that Claude Opus 5.6 answered; see grok-acted.bmp"));
    }
    ui.back("grok-back")?;
    // Asked privately to act, its steps show in the message as it takes
    // them, read from what Claude Code prints, and the answer counts them.
    // The page closed with the conversation still open, so opening it again
    // moves no focus: the message box is clicked.
    let window = open_the_test_dm(phoenix, captures, "grok-steps-dm")?;
    let capture = screen::capture(window)?;
    let placeholder = format!("message@{}", crate::live::CONVERSATION.to_lowercase());
    let message_box = screen::read_text(&capture)?
        .into_iter()
        .find(|line| squeezed(&line.text).contains(&placeholder))
        .ok_or("the message box's placeholder is not shown")?;
    let (x, y) = message_box.center();
    screen::click(window, x, y);
    thread::sleep(Duration::from_secs(1));
    let before = phoenix.log().matches("ran claude:").count();
    // The ping keeps it working for about 20 seconds, with a step taken.
    send_a_command(
        window,
        captures,
        "/claude",
        "privately",
        "run the shell command echo stream-check, then the shell command ping -n 20 127.0.0.1, then say done",
    )?;
    let deadline = Instant::now() + Duration::from_secs(300);
    let mut working = 0;
    let mut stepped = false;
    while phoenix.log().matches("ran claude:").count() == before {
        if Instant::now() > deadline {
            return Err("/claude never ran Claude Code to act".into());
        }
        // What it shows while it works, the last half minute of it kept to
        // look at: a step it took, above the time it has taken.
        thread::sleep(Duration::from_secs(3));
        working = working % 10 + 1;
        let capture = screen::capture(window)?;
        capture.save(&captures.join(format!("grok-steps-working-{working}.bmp")));
        let lines = screen::read_text(&capture)?;
        // "Ran `echo stream-check`", or "Ran a command: …" with the
        // description Claude Code gave it.
        stepped |= lines.iter().any(|line| line.text.trim_start().starts_with("Ran "))
            && lines.iter().any(|line| line.text.contains("Working on it"));
    }
    if !stepped {
        return Err("no step showed in the private message while Claude Code worked".into());
    }
    let deadline = Instant::now() + Duration::from_secs(20);
    loop {
        let lines = shown(window, captures, "grok-steps")?;
        if lines.iter().any(|shown| shown.text.contains("Claude Code") && shown.text.contains("step")) {
            break;
        }
        if Instant::now() > deadline {
            let read: Vec<&str> = lines.iter().map(|shown| shown.text.as_str()).collect();
            return Err(format!("the private answer counts no steps; chat reads {read:?}"));
        }
        thread::sleep(Duration::from_secs(1));
    }
    set_up_an_automation(phoenix, window, captures)
}

/// Asked privately to look past the conversation, the keyword's agent uses
/// the Discord tools Agents serves it, which the plugin logs a count of.
/// One whose subscription is out of usage says so in chat, and is passed
/// over: nothing here can check it until it has some again.
fn use_the_discord_tools(phoenix: &Phoenix, window: HWND, captures: &Path, keyword: &str) -> Result {
    let used = format!("@{keyword}'s run used its Discord tools");
    let before = phoenix.log().matches(&used).count();
    let ran = format!("ran {keyword}: exit code");
    let runs = phoenix.log().matches(&ran).count();
    // Typed into the message box, wherever a click before left the focus.
    let placeholder = format!("message@{}", crate::live::CONVERSATION.to_lowercase());
    let message_box = screen::read_text(&screen::capture(window)?)?
        .into_iter()
        .find(|line| squeezed(&line.text).contains(&placeholder))
        .ok_or("the message box's placeholder is not shown")?;
    let (x, y) = message_box.center();
    screen::click(window, x, y);
    thread::sleep(Duration::from_secs(1));
    send_a_command(
        window,
        captures,
        &format!("/{keyword}"),
        "privately",
        "use your Discord tools to find how many servers I am in, and answer with that number only",
    )?;
    let deadline = Instant::now() + Duration::from_secs(240);
    while phoenix.log().matches(&used).count() == before {
        if Instant::now() > deadline {
            shown(window, captures, &format!("{keyword}-discord-tools"))?;
            return Err(format!("@{keyword} never used its Discord tools; see {keyword}-discord-tools.bmp and the log"));
        }
        if phoenix.log().matches(&ran).count() > runs
            && shown(window, captures, &format!("{keyword}-discord-tools"))?.iter().any(|line| line.text.contains("usage limit"))
        {
            println!("Agents: @{keyword}'s Discord tools were NOT checked: its subscription is out of usage");
            return Ok(());
        }
        thread::sleep(Duration::from_secs(2));
    }
    let log = phoenix.log();
    let line = log.lines().rev().find(|line| line.contains(&used)).unwrap_or_default();
    println!("Agents: {}", line.trim());
    Ok(())
}

/// Asked privately for something from now on, Claude sets up an automation,
/// which the plugin then runs itself: a reaction to the next message sent
/// in the conversation, once.
fn set_up_an_automation(phoenix: &Phoenix, window: HWND, captures: &Path) -> Result {
    let before = phoenix.log().matches("ran claude:").count();
    send_a_command(
        window,
        captures,
        "/claude",
        "privately",
        "from now on react to messages I send here with a banana emoji, for my next message only, then stop",
    )?;
    let deadline = Instant::now() + Duration::from_secs(180);
    while phoenix.log().matches("ran claude:").count() == before {
        if Instant::now() > deadline {
            return Err("/claude never ran Claude Code to set up the automation".into());
        }
        thread::sleep(Duration::from_secs(2));
    }
    let deadline = Instant::now() + Duration::from_secs(20);
    loop {
        let lines = shown(window, captures, "grok-automation")?;
        if lines.iter().any(|shown| shown.text.contains("set up the automation")) {
            break;
        }
        if Instant::now() > deadline {
            let read: Vec<&str> = lines.iter().map(|shown| shown.text.as_str()).collect();
            return Err(format!("the private answer does not say an automation was set up; chat reads {read:?}"));
        }
        thread::sleep(Duration::from_secs(1));
    }
    // The plugin logs "automation 1 ran" each time it has reacted.
    let runs = |log: &str| log.lines().filter(|line| line.contains("automation ") && line.trim_end().ends_with(" ran")).count();
    if runs(&phoenix.log()) != 0 {
        return Err("an automation ran before any message was sent".into());
    }
    let refused = phoenix.log().matches("could not be added").count();
    let line = format!("automation check {}", stamp());
    screen::type_text(window, &line);
    screen::press_enter(window);
    let deadline = Instant::now() + Duration::from_secs(20);
    while runs(&phoenix.log()) == 0 {
        if Instant::now() > deadline {
            shown(window, captures, "grok-automation-not-run")?;
            return Err(format!("no automation ran for \"{line}\""));
        }
        thread::sleep(Duration::from_secs(1));
    }
    thread::sleep(Duration::from_secs(3));
    shown(window, captures, "grok-automation-ran")?;
    if phoenix.log().matches("could not be added").count() > refused {
        return Err("the automation's reaction was refused".into());
    }
    // Run once, it is gone: the next message gets nothing.
    screen::type_text(window, &format!("automation over {}", stamp()));
    screen::press_enter(window);
    thread::sleep(Duration::from_secs(8));
    shown(window, captures, "grok-automation-over")?;
    match runs(&phoenix.log()) {
        1 => Ok(()),
        ran => Err(format!("the automation for the next message only ran {ran} times")),
    }
}

/// Asks the page's question with `keyword` and checks the answer, shown
/// under its heading on the page, which it gives back: the conversation
/// behind the page has a banana of its own.
fn ask_on_the_page(ui: &crate::e2e::Ui, keyword: &str, name: &str) -> Result<String> {
    ui.scroll_to("Question", true, &format!("{name}-question"))?;
    ui.type_beside("Question", &format!("@{keyword} which yellow fruit do monkeys love, one word"), &format!("{name}-typed"))?;
    thread::sleep(Duration::from_secs(1));
    let (x, y) = ui.scroll_to("Ask", true, &format!("{name}-ask"))?.center();
    screen::click(ui.window, x, y);
    // The page's own answer is headed "@grok answered in 9 s (Grok CLI)".
    // The last request reads much the same, "@grok in 9 s with Grok CLI",
    // and is not the one asked for here.
    let answered = format!("{keyword} answered");
    let headed = |text: &str| {
        let text = text.to_lowercase();
        text.contains(&answered) && !text.contains(" with ")
    };
    let deadline = Instant::now() + Duration::from_secs(150);
    loop {
        let (capture, lines) = ui.read(name)?;
        if let Some(heading) = lines.iter().find(|line| headed(&line.text)) {
            let under = lines.iter().any(|line| {
                line.y > heading.y && line.y < heading.bottom + 80 && line.x >= heading.x - 20 && line.text.to_lowercase().contains("banana")
            });
            if under {
                println!("Agents' page: {}", heading.text);
                return Ok(heading.text.clone());
            }
            return Err(ui.failure(&format!("@{keyword}'s answer on the page is not banana"), name, &lines));
        }
        if Instant::now() > deadline {
            return Err(ui.failure(&format!("the page never showed @{keyword}'s answer"), name, &lines));
        }
        // The answer is below the Ask button: the page is scrolled to it.
        let (x, y) = (capture.width / 2 + 100, capture.height / 2);
        screen::hover(ui.window, x, y);
        screen::scroll(ui.window, x, y, -3);
        thread::sleep(Duration::from_secs(2));
    }
}

/// Sends a link with a tracking parameter and checks ClearURLs removed it.
fn send_a_tracked_link(phoenix: &Phoenix, captures: &Path) -> Result {
    let (line, lines) =
        send_a_line(phoenix, captures, "clear", "clear check https://example.com/page?utm_source=check&keep=1")?;
    let shown = stamped_line(&lines, &line)?;
    if shown.contains("utm") || !shown.contains("keep=1") {
        return Err(format!("the sent line reads \"{shown}\", not the cleaned link"));
    }
    Ok(())
}

/// Writes TextReplace a rule in the table on its page, sends a line it
/// applies to, and checks the line was sent replaced.
fn send_with_a_rule(phoenix: &Phoenix, captures: &Path) -> Result {
    let window = screen::find_window(phoenix.pid).ok_or("Phoenix has no window")?;
    let shown = |text: &str| text.starts_with("Find, or");
    crate::e2e::plugin_page(phoenix, window, captures, "TextReplace", shown, "replace-page")?;
    crate::e2e::type_in_cell(phoenix, window, captures, "Find, or", "brbcheck", "replace-find")?;
    // The row has its text now, and an empty one is under it: the cell
    // beside the text is the first of the two.
    let deadline = Instant::now() + Duration::from_secs(15);
    let beside = loop {
        let lines = crate::e2e::read_page(phoenix, window, captures, "replace-found")?;
        let empty = lines.iter().filter(|line| line.text.starts_with("Replace with"));
        let (first, last) = (empty.clone().min_by_key(|line| line.y), empty.max_by_key(|line| line.y));
        if let (Some(first), Some(last)) = (first, last)
            && last.y > first.y + 20
        {
            break first.clone();
        }
        if Instant::now() > deadline {
            return Err("no row was added under the rule; see replace-found.bmp".into());
        }
        thread::sleep(Duration::from_millis(400));
    };
    crate::e2e::type_in(phoenix, window, captures, &beside, "be right back check");
    thread::sleep(Duration::from_secs(2));
    crate::e2e::read_page(phoenix, window, captures, "replace-rule")?;
    screen::press_escape(window);
    thread::sleep(Duration::from_secs(1));
    let (line, lines) = send_a_line(phoenix, captures, "replace", "brbcheck")?;
    let shown = stamped_line(&lines, &line)?;
    if shown.contains("be right back check") { Ok(()) } else { Err(format!("the sent line reads \"{shown}\", not replaced")) }
}

/// Writes KeywordNotify a keyword in the table on its page and sends a line
/// that has it.
fn send_a_keyword(phoenix: &Phoenix, captures: &Path) -> Result {
    let window = screen::find_window(phoenix.pid).ok_or("Phoenix has no window")?;
    let shown = |text: &str| text.starts_with("Keyword, or");
    crate::e2e::plugin_page(phoenix, window, captures, "KeywordNotify", shown, "keyword-page")?;
    crate::e2e::type_in_cell(phoenix, window, captures, "Keyword, or", "keyword check", "keyword-cell")?;
    // It is told to the plugin a moment after it is typed.
    thread::sleep(Duration::from_secs(2));
    screen::press_escape(window);
    thread::sleep(Duration::from_secs(1));
    let (line, lines) = send_a_line(phoenix, captures, "keyword", "Keyword Check")?;
    stamped_line(&lines, &line)?;
    phoenix.wait_for_log("a keyword matched one of your own messages", 1, Duration::from_secs(30))?;
    // The page has the keyword; the account's own message is not kept.
    let lines = crate::e2e::plugin_page(phoenix, window, captures, "KeywordNotify", |text| text == "Matches", "keyword-matches")?;
    if !lines.iter().any(|shown| shown.text == "keyword check") || !lines.iter().any(|shown| shown.text.contains("No matches yet")) {
        return Err("the page does not show the keyword and no matches; see keyword-matches.bmp".into());
    }
    Ok(())
}

/// Opens RelationshipNotifier's page and checks it counts what it watches.
fn show_what_is_watched(phoenix: &Phoenix, captures: &Path) -> Result {
    phoenix.wait_for_log("[protonncord.relationship-notifier] knows", 1, Duration::from_secs(150))?;
    let window = screen::find_window(phoenix.pid).ok_or("Phoenix has no window")?;
    let lines = crate::e2e::plugin_page(phoenix, window, captures, "RelationshipNotifier", |text| text == "Recent", "relationship-page")?;
    let counts = lines.iter().any(|shown| shown.text.contains("friends") && shown.text.contains("servers") && shown.text.contains("group DMs"));
    if !counts {
        return Err("the page does not count the friends, servers and group DMs watched; see relationship-page.bmp".into());
    }
    Ok(())
}

/// The account's ID, as the host logs it once Discord's session is known.
fn account_id(phoenix: &Phoenix) -> Result<String> {
    const READY: &str = "Discord session ready for account ";
    phoenix.wait_for_log(READY, 1, Duration::from_secs(120))?;
    let log = phoenix.log();
    let id: String = log
        .split(READY)
        .nth(1)
        .map(|rest| rest.chars().take_while(char::is_ascii_digit).collect())
        .unwrap_or_default();
    if id.is_empty() { Err("the log names no account".into()) } else { Ok(id) }
}

/// Sets a text option on the plugin's page: types `text` in the field
/// beside `row` and leaves the field, which sends it to the plugin.
fn set_text_option(phoenix: &Phoenix, captures: &Path, plugin: &str, row: &str, text: &str, name: &str) -> Result {
    let window = screen::find_window(phoenix.pid).ok_or("Phoenix has no window")?;
    crate::e2e::plugin_page(phoenix, window, captures, plugin, |shown| shown == row, &format!("{name}-page"))?;
    crate::e2e::type_in_row(phoenix, window, captures, row, text, &format!("{name}-page"))?;
    // The plugin publishes its page again with what it saved: the field
    // holds that, where it showed its placeholder.
    thread::sleep(Duration::from_secs(2));
    let shown = crate::e2e::shown_in_row(phoenix, window, captures, row, &format!("{name}-saved"))?;
    if ["Type here", "User ", "Names "].iter().any(|hint| shown.starts_with(hint)) {
        return Err(format!("the \"{row}\" field is empty after typing; see {name}-saved.bmp"));
    }
    // Back to the conversations.
    screen::press_escape(window);
    thread::sleep(Duration::from_secs(2));
    Ok(())
}

/// Chooses other times on CustomIdle's page, and waits for Phoenix to read
/// the last input with each.
fn go_idle_later(phoenix: &Phoenix, captures: &Path) -> Result {
    const ROW: &str = "Go idle after";
    phoenix.wait_for_log("idle after 30 minutes", 1, Duration::from_secs(90))?;
    let window = screen::find_window(phoenix.pid).ok_or("Phoenix has no window")?;
    crate::e2e::plugin_page(phoenix, window, captures, "CustomIdle", |shown| shown == ROW, "idle-page")?;
    for (option, said, name) in [("45 minutes", "idle after 45 minutes", "idle-45"), ("Never", "idle never", "idle-never")] {
        crate::e2e::choose_in_row(phoenix, window, captures, ROW, option, option, name)?;
        phoenix.wait_for_log(said, 1, Duration::from_secs(40))?;
        let shown = crate::e2e::shown_in_row(phoenix, window, captures, ROW, name)?;
        if shown != option {
            return Err(format!("the dropdown shows {shown:?} after {option} was chosen; see {name}.bmp"));
        }
    }
    Ok(())
}

/// Types a number past its range in Jumpscare's option on the page that is
/// open, which the field then shows the end of, and a word, which leaves it;
/// then a number whose first digit alone is another, stopping after it.
fn hold_a_number(phoenix: &Phoenix, window: HWND, captures: &Path) -> Result {
    const ROW: &str = "One in this many channels";
    for (typed, wanted, name) in [("5000000", "1000000", "chance-most"), ("soon", "1000000", "chance-word"), ("0", "1", "chance-least")] {
        crate::e2e::type_in_row(phoenix, window, captures, ROW, typed, name)?;
        thread::sleep(Duration::from_secs(2));
        let shown = crate::e2e::shown_in_row(phoenix, window, captures, ROW, name)?;
        if shown != wanted {
            return Err(format!("the field shows {shown:?} after \"{typed}\" was typed, not {wanted}; see {name}.bmp"));
        }
    }
    crate::e2e::type_slowly_in_row(phoenix, window, captures, ROW, &["1", "20"], "chance-slow")?;
    thread::sleep(Duration::from_secs(2));
    let shown = crate::e2e::shown_in_row(phoenix, window, captures, ROW, "chance-slow")?;
    if shown != "120" {
        return Err(format!("the field shows {shown:?} after \"1\", a pause and \"20\", not 120; see chance-slow.bmp"));
    }
    println!("Jumpscare: a number past its range becomes the end of it, a word leaves it, and one typed slowly is whole.");
    Ok(())
}

/// Puts the account itself on MessageNotifier's list and sends a line. It is
/// on no list of people the page has, but its picture beside its messages has
/// a menu as anybody's does: every message in the test DM is the account's.
fn notify_for_yourself(phoenix: &Phoenix, captures: &Path) -> Result {
    let (line, lines) = send_a_line(phoenix, captures, "notifier", "Message notifier first")?;
    stamped_line(&lines, &line)?;
    let window = screen::find_window(phoenix.pid).ok_or("Phoenix has no window")?;
    let capture = screen::capture(window)?;
    let (_, picture) = author_names(&capture, &screen::read_text(&capture)?)
        .pop()
        .ok_or("no author line is shown to open the account's menu on; see notifier-sent.bmp")?;
    click_in_menu(window, captures, "notifier-own", picture, None, "Always Notify Me")?;
    thread::sleep(Duration::from_secs(2));
    let (line, lines) = send_in_the_open_dm(window, captures, "notifier-again", "Message notifier check")?;
    stamped_line(&lines, &line)?;
    Ok(())
}

/// Sends a line in the @Protonn DM, which PingNotifications' DM rule
/// matches and leaves out as the account's own.
fn send_an_own_ping(phoenix: &Phoenix, captures: &Path) -> Result {
    let (line, lines) = send_a_line(phoenix, captures, "ping", "Ping notifications check")?;
    stamped_line(&lines, &line)?;
    Ok(())
}

/// Sends a line in the @Protonn DM, which ToastNotifications leaves out as
/// the account's own, then shows the example card from its page, reads it
/// in the window's bottom right corner and closes it with a click.
fn show_a_toast(phoenix: &Phoenix, captures: &Path) -> Result {
    let (line, lines) = send_a_line(phoenix, captures, "toast", "Toast notifications check")?;
    stamped_line(&lines, &line)?;
    let window = screen::find_window(phoenix.pid).ok_or("Phoenix has no window")?;
    crate::e2e::plugin_page(phoenix, window, captures, "ToastNotifications", |text| text == "Try it", "toast-page")?;
    press_in_row(window, captures, "Try it", "Show", "toast-show")?;
    phoenix.wait_for_log("showed a card in toast-1", 1, Duration::from_secs(15))?;
    phoenix.wait_for_log("drew an avatar on a card", 1, Duration::from_secs(30))?;
    let deadline = Instant::now() + Duration::from_secs(15);
    let card = loop {
        let capture = screen::capture(window)?;
        capture.save(&captures.join("toast-card.bmp"));
        let lines = screen::read_text(&capture)?;
        let found = lines.iter().find(|line| {
            line.text.contains("This is how a message") && line.x > capture.width / 2 && line.y > capture.height / 2
        });
        if let Some(found) = found {
            if !lines.iter().any(|line| line.text == "ToastNotifications" && line.y > capture.height / 2) {
                return Err("the card has no title; see toast-card.bmp".into());
            }
            break found.center();
        }
        if Instant::now() > deadline {
            return Err("no card is drawn in the bottom right corner; see toast-card.bmp".into());
        }
        thread::sleep(Duration::from_millis(500));
    };
    if !screen::click_surface(window, card.0, card.1) {
        return Err("the card is not a surface over Phoenix's window".into());
    }
    phoenix.wait_for_log("a card was closed", 1, Duration::from_secs(10))?;
    thread::sleep(Duration::from_secs(1));
    let capture = screen::capture(window)?;
    capture.save(&captures.join("toast-closed.bmp"));
    if screen::read_text(&capture)?.iter().any(|line| line.text.contains("This is how a message")) {
        return Err("the card is still drawn after the click; see toast-closed.bmp".into());
    }
    screen::press_escape(window);
    thread::sleep(Duration::from_secs(1));
    Ok(())
}

//// CommandPalette: with a server channel open to read, its chord (posted
/// to the test Phoenix with Ctrl and Shift held) opens the palette over
/// Phoenix's window, read in a capture. "first" typed into it leaves "Go to
/// the first message" on top, and Enter runs it. Its page lists the chord
/// under Shortcuts.
fn run_from_the_command_palette(phoenix: &Phoenix, captures: &Path) -> Result {
    const ACTION: &str = "Go to the first message";
    let (window, _) = crate::live::open_server_channel(phoenix, captures, "palette")?;
    screen::hold_shift(phoenix.pid, window, true)?;
    let pressed = screen::press_with_control(phoenix.pid, window, 0x50, 0x19);
    screen::hold_shift(phoenix.pid, window, false)?;
    pressed?;
    phoenix.wait_for_log("Ctrl+Shift+P was pressed; Phoenix was not given it", 1, Duration::from_secs(10))?;
    phoenix.wait_for_log("opened the palette with", 1, Duration::from_secs(10))?;
    thread::sleep(Duration::from_millis(500));
    let surface = *screen::overlays(window).first().ok_or("the palette is not a surface over Phoenix's window")?;
    let capture = screen::capture(window)?;
    capture.save(&captures.join("palette-open.bmp"));
    let lines = screen::read_text(&capture)?;
    if !lines.iter().any(|line| line.text.contains("Enter to open")) || !lines.iter().any(|line| line.text == ACTION) {
        return Err("the palette or its actions are not drawn; see palette-open.bmp".into());
    }
    screen::type_text(surface, "first");
    let deadline = Instant::now() + Duration::from_secs(10);
    let (capture, lines) = loop {
        thread::sleep(Duration::from_millis(500));
        let capture = screen::capture(window)?;
        let lines = screen::read_text(&capture)?;
        let narrowed = !lines.iter().any(|line| line.text == "Copy the channel's ID");
        if narrowed || Instant::now() > deadline {
            break (capture, lines);
        }
    };
    capture.save(&captures.join("palette-typed.bmp"));
    // What was typed, then the one row left.
    let typed = lines.iter().find(|line| line.text == "first").ok_or("what was typed is not in the palette; see palette-typed.bmp")?;
    let first = lines
        .iter()
        .filter(|line| line.y > typed.bottom + 8 && (line.x - typed.x).abs() < 40)
        .min_by_key(|line| line.y)
        .ok_or("the palette has no rows; see palette-typed.bmp")?;
    if first.text != ACTION || lines.iter().any(|line| line.text == "Copy the channel's ID") {
        screen::press_escape(surface);
        return Err(format!("the palette was not narrowed to \"{ACTION}\"; see palette-typed.bmp"));
    }
    screen::press_enter(surface);
    phoenix.wait_for_log("went to the first message", 1, Duration::from_secs(10))?;
    phoenix.wait_for_log("[chat] moved the open channel to a message", 1, Duration::from_secs(10))?;
    thread::sleep(Duration::from_secs(1));
    if !screen::overlays(window).is_empty() {
        return Err("the palette is still over Phoenix's window after Enter".into());
    }
    screen::capture(window)?.save(&captures.join("palette-ran.bmp"));
    shortcut_on_the_page(phoenix, window, captures, "CommandPalette", "Ctrl+Shift+P")
}

/// Opens a plugin's page and finds `chord` under its Shortcuts.
fn shortcut_on_the_page(phoenix: &Phoenix, window: HWND, captures: &Path, title: &str, chord: &str) -> Result {
    let lines = crate::e2e::plugin_page(phoenix, window, captures, title, |text| text == "Shortcuts", "shortcuts-page")?;
    let heading = lines.iter().find(|line| line.text == "Shortcuts").ok_or("the page has no Shortcuts section")?;
    let loose = |text: &str| text.chars().filter(|c| !c.is_whitespace()).collect::<String>().to_lowercase();
    if !lines.iter().any(|line| line.y > heading.y && loose(&line.text).contains(&loose(chord))) {
        return Err(format!("{chord} is not listed under Shortcuts; see shortcuts-page.bmp"));
    }
    screen::press_escape(window);
    thread::sleep(Duration::from_secs(1));
    Ok(())
}

/// Jumpscare: once the face and song are fetched, its page's Try it shows
/// the scare. It is on the window for 0.7 seconds: captures are taken one
/// after another through it, and one must show the face, much whiter in
/// the middle of the window than before.
fn show_the_jumpscare(phoenix: &Phoenix, captures: &Path) -> Result {
    phoenix.wait_for_log("the scare is ready", 1, Duration::from_secs(90))?;
    let window = screen::find_window(phoenix.pid).ok_or("Phoenix has no window")?;
    crate::e2e::plugin_page(phoenix, window, captures, "Jumpscare", |text| text == "Try it", "scare-page")?;
    // The share of near-white pixels in the middle of a capture.
    let white = |capture: &screen::Capture| {
        let (mut white, mut all) = (0usize, 0usize);
        for y in (capture.height / 4..capture.height * 3 / 4).step_by(4) {
            for x in (capture.width / 4..capture.width * 3 / 4).step_by(4) {
                all += 1;
                if capture.pixel(x, y).iter().all(|&channel| channel > 225) {
                    white += 1;
                }
            }
        }
        white as f64 / all.max(1) as f64
    };
    let before = white(&screen::capture(window)?);
    press_in_row(window, captures, "Try it", "Show", "scare-try")?;
    let started = Instant::now();
    let mut most = (0.0, None);
    let mut taken = 0;
    while started.elapsed() < Duration::from_millis(1500) {
        let capture = screen::capture(window)?;
        let share = white(&capture);
        if share > most.0 {
            most = (share, Some(capture));
        }
        taken += 1;
    }
    phoenix.wait_for_log("jumpscared", 1, Duration::from_secs(5))?;
    let (share, capture) = most;
    let capture = capture.ok_or("no capture was taken")?;
    capture.save(&captures.join("scare.bmp"));
    println!("scare: {taken} captures; the middle was {:.0}% white, {:.0}% before", share * 100.0, before * 100.0);
    if share < before + 0.15 {
        return Err("no capture shows the scare's face; see scare.bmp".into());
    }
    thread::sleep(Duration::from_secs(1));
    if !screen::overlays(window).is_empty() {
        return Err("the scare is still over the window after 0.7 seconds".into());
    }
    hold_a_number(phoenix, window, captures)?;
    screen::press_escape(window);
    thread::sleep(Duration::from_secs(1));
    Ok(())
}

/// CursorBuddy: Oneko runs to where the mouse is posted over the window,
/// then to a second spot, and rests near each.
fn chase_the_mouse(phoenix: &Phoenix, captures: &Path) -> Result {
    phoenix.wait_for_log("Oneko follows the mouse", 1, Duration::from_secs(90))?;
    let window = screen::wait_for_window(phoenix.pid, Duration::from_secs(30))?;
    let home = screen::capture(window)?;
    for (at, (x, y)) in [(home.width * 2 / 3, home.height / 2), (home.width / 3, home.height * 3 / 4)].into_iter().enumerate() {
        // Posted several times: Phoenix's own moves would not follow.
        let deadline = Instant::now() + Duration::from_secs(20);
        let rested = loop {
            screen::hover(window, x, y);
            thread::sleep(Duration::from_millis(500));
            let near = screen::overlays(window).into_iter().filter_map(|surface| screen::surface_rect(window, surface)).find(
                |&(left, top, right, bottom)| {
                    let (cx, cy) = ((left + right) / 2, (top + bottom) / 2);
                    (cx - x).abs() < 120 && (cy - y).abs() < 120
                },
            );
            if near.is_some() || Instant::now() > deadline {
                break near;
            }
        };
        let capture = screen::capture(window)?;
        capture.save(&captures.join(format!("buddy-{at}.bmp")));
        if rested.is_none() {
            return Err(format!("Oneko did not come to the mouse at {x}, {y}; see buddy-{at}.bmp"));
        }
    }
    Ok(())
}

/// Opens VoiceJoinMessages' page once voice changes arrive.
fn show_the_voice_page(phoenix: &Phoenix, captures: &Path) -> Result {
    phoenix.wait_for_log("voice changes are arriving", 1, Duration::from_secs(240))?;
    let window = screen::find_window(phoenix.pid).ok_or("Phoenix has no window")?;
    crate::e2e::plugin_page(phoenix, window, captures, "VoiceJoinMessages", |text| text == "Recent", "voice-page")?;
    Ok(())
}

/// Opens IRememberYou's page once Discord is ready and checks it counts
/// the people it keeps.
fn show_who_is_remembered(phoenix: &Phoenix, captures: &Path) -> Result {
    phoenix.wait_for_log("[protonncord.i-remember-you] remembers", 1, Duration::from_secs(150))?;
    let window = screen::find_window(phoenix.pid).ok_or("Phoenix has no window")?;
    let lines = crate::e2e::plugin_page(phoenix, window, captures, "IRememberYou", |text| text.ends_with(" people"), "remember-page")?;
    if !lines.iter().any(|line| line.text == "Remembered") {
        return Err("the page has no Remembered section; see remember-page.bmp".into());
    }
    Ok(())
}

/// Sends a line in the @Protonn DM, which answers it, and checks Ghosted's
/// page.
fn answer_a_dm(phoenix: &Phoenix, captures: &Path) -> Result {
    let (line, lines) = send_a_line(phoenix, captures, "ghosted", "Ghosted check")?;
    stamped_line(&lines, &line)?;
    phoenix.wait_for_log("[protonncord.ghosted] you ", 1, Duration::from_secs(30))?;
    let window = screen::find_window(phoenix.pid).ok_or("Phoenix has no window")?;
    crate::e2e::plugin_page(phoenix, window, captures, "Ghosted", |text| text.contains("waiting for you"), "ghosted-page")?;
    Ok(())
}

/// Opens Discord's Notifications settings and clicks Preview Sound, which
/// plays at NotificationVolume's volume.
fn preview_a_notification_sound(phoenix: &Phoenix, captures: &Path) -> Result {
    preview_sound(phoenix, captures, "the notification sound preview plays at 0%")
}

/// Clicks Preview Sound on Discord's Notifications settings, waits for
/// `logged`, and closes the settings.
fn preview_sound(phoenix: &Phoenix, captures: &Path, logged: &str) -> Result {
    let window = screen::find_window(phoenix.pid).ok_or("Phoenix has no window")?;
    let is_preview = |text: &str| text.to_ascii_lowercase().contains("preview sound");
    crate::e2e::phoenix_settings_page(phoenix, window, captures, "Notifications", |text| text == "Notifications", "volume-page")?;
    let mut preview = None;
    for attempt in 0..12 {
        let capture = screen::capture(window)?;
        let name = format!("volume-page-{attempt}");
        capture.save(&captures.join(format!("{name}.bmp")));
        let lines = screen::read_text(&capture)?;
        if let Some(line) = lines.iter().find(|line| is_preview(&line.text) && line.x > capture.width / 4) {
            // The link is the line's end: "... Preview Sound".
            let words = line.text.len().max(1) as i32;
            let start = line.text.to_ascii_lowercase().find("preview sound").unwrap_or(0) as i32;
            let x = line.x + (line.right - line.x) * (start + 6) / words;
            preview = Some((x, line.center().1, name));
            break;
        }
        screen::scroll(window, capture.width * 2 / 3, capture.height / 2, -3);
        thread::sleep(Duration::from_millis(700));
    }
    let (x, y, name) = preview.ok_or("the Notifications page has no Preview Sound; see volume-page-*.bmp")?;
    println!("Preview Sound in {name}.bmp at {x},{y}");
    screen::click(window, x, y);
    phoenix.wait_for_log(logged, 1, Duration::from_secs(15))?;
    screen::press_escape(window);
    Ok(())
}

/// CustomSounds with a silent file kept for New Message: the preview plays
/// it; the page names it; Mute, picked under Replace a sound, takes another
/// silent file from the Open dialog; Reset gives New Message back to
/// Phoenix.
fn choose_sounds(phoenix: &Phoenix, captures: &Path) -> Result {
    preview_sound(phoenix, captures, "Phoenix plays a plugin's file")?;
    thread::sleep(Duration::from_secs(2));
    let window = screen::find_window(phoenix.pid).ok_or("Phoenix has no window")?;
    let lines = crate::e2e::plugin_page(phoenix, window, captures, "CustomSounds", |text| text == "New Message", "sounds-page")?;
    if !lines.iter().any(|line| line.text.contains("check-tone")) {
        let read: Vec<&str> = lines.iter().map(|line| line.text.as_str()).collect();
        return Err(format!("the page does not name the kept file under New Message; it reads {read:?}"));
    }
    let file = captures.join("mute-check.wav");
    std::fs::write(&file, silent_wav(200)).map_err(|error| error.to_string())?;
    crate::e2e::choose_in_row(phoenix, window, captures, "Replace a sound", "Mute", "Mute", "sounds-mute")?;
    let (dialog, _) = plugin_window(phoenix, captures, "Open", "sounds-open")?;
    let Some(name_box) = screen::file_name_box(dialog) else {
        screen::press_button(dialog, "Cancel");
        return Err("the Open dialog has no file name box; see sounds-open.bmp".into());
    };
    let typed = file.display().to_string();
    screen::clear_text(name_box);
    screen::type_text(name_box, &typed);
    thread::sleep(Duration::from_secs(1));
    if screen::text_of(name_box) != typed {
        screen::press_button(dialog, "Cancel");
        return Err("the file name did not take; cancelled".into());
    }
    screen::press_enter(name_box);
    phoenix.wait_for_log("Mute plays a file of the user's now", 1, Duration::from_secs(15))?;
    wait_for_page(window, captures, "sounds-chosen", |lines| lines.iter().any(|line| line.text.contains("mute-check")))?;
    press_in_row(window, captures, "New Message", "Reset", "sounds-reset")?;
    phoenix.wait_for_log("the sound message1 is Phoenix's again", 1, Duration::from_secs(15))?;
    wait_for_page(window, captures, "sounds-back", |lines| !lines.iter().any(|line| line.text.contains("check-tone")))?;
    screen::press_escape(window);
    Ok(())
}

/// Plays Incoming Ring's preview on Discord's Notifications settings, which
/// SecretRingTone has play the secret ringtone, and closes the settings.
fn preview_the_ringtone(phoenix: &Phoenix, captures: &Path) -> Result {
    let window = screen::find_window(phoenix.pid).ok_or("Phoenix has no window")?;
    crate::e2e::phoenix_settings_page(phoenix, window, captures, "Notifications", |text| text == "Notifications", "ring-page")?;
    let mut ring = None;
    for attempt in 0..12 {
        let capture = screen::capture(window)?;
        let name = format!("ring-page-{attempt}");
        capture.save(&captures.join(format!("{name}.bmp")));
        let lines = screen::read_text(&capture)?;
        // The row's Preview Sound link is the first one under its title;
        // the title itself is left alone, as the row is a setting.
        let preview = lines.iter().find(|line| squeezed(&line.text) == "incomingring").and_then(|title| {
            lines
                .iter()
                .filter(|line| squeezed(&line.text) == "previewsound" && line.y > title.y && line.y < title.y + 60)
                .min_by_key(|line| line.y)
        });
        if let Some(line) = preview {
            ring = Some((line.center(), name));
            break;
        }
        screen::scroll(window, capture.width * 2 / 3, capture.height / 2, -3);
        thread::sleep(Duration::from_millis(700));
    }
    let ((x, y), name) = ring.ok_or("Incoming Ring has no Preview Sound on the Notifications page; see ring-page-*.bmp")?;
    println!("Incoming Ring's Preview Sound in {name}.bmp at {x},{y}");
    screen::click(window, x, y);
    let played = phoenix.wait_for_log("Phoenix plays its sound call_ringing_beat for its sound call_ringing", 1, Duration::from_secs(15));
    screen::capture(window)?.save(&captures.join("ring-clicked.bmp"));
    screen::press_escape(window);
    played?;
    Ok(())
}

/// Sends a text file through the Open dialog and checks the file under the
/// line no longer carries its name.
fn send_an_anonymised_file(phoenix: &Phoenix, captures: &Path) -> Result {
    let file = format!("anonymise-{}.txt", stamp());
    let (line, _) = send_a_file(phoenix, captures, "anonymise", &file, b"anonymise file names check\n", "anonymise check")?;
    let card = card_under(phoenix, captures, "anonymise", &line)?;
    if shows_file(&card, &file) || squeezed(&card).contains("anonymise-") || !squeezed(&card).contains("txt") {
        return Err(format!("the file under the line reads {card:?}, not a random name; see anonymise-sent.bmp"));
    }
    println!("The file was sent as {card:?}.");
    Ok(())
}

/// Sends a `.m4b` file and checks it was sent as `.m4a`.
fn send_a_rare_extension(phoenix: &Phoenix, captures: &Path) -> Result {
    let file = format!("extension-{}.m4b", stamp());
    let (line, _) = send_a_file(phoenix, captures, "extension", &file, &silent_wav(200), "file extension check")?;
    let card = card_under(phoenix, captures, "extension", &line)?;
    if !shows_file(&card, &file) || !squeezed(&card).contains("m4a") {
        return Err(format!("the file under the line reads {card:?}, not {file} as .m4a; see extension-sent.bmp"));
    }
    println!("The file was sent as {card:?}.");
    Ok(())
}

/// Sends a `.blend` file and checks it was sent as a ZIP archive of the
/// same name.
fn send_a_zipped_file(phoenix: &Phoenix, captures: &Path) -> Result {
    let file = format!("zipper-{}.blend", stamp());
    let (line, _) = send_a_file(phoenix, captures, "zipper", &file, b"auto zipper check\n", "auto zipper check")?;
    let card = card_under(phoenix, captures, "zipper", &line)?;
    if !shows_file(&card, &file) || !squeezed(&card).contains("zip") {
        return Err(format!("the file under the line reads {card:?}, not {file} as .zip; see zipper-sent.bmp"));
    }
    println!("The file was sent as {card:?}.");
    Ok(())
}

/// The text under the sent `line`, the file's card, with the chat at its
/// newest messages.
fn card_under(phoenix: &Phoenix, captures: &Path, name: &str, line: &str) -> Result<String> {
    let window = screen::find_window(phoenix.pid).ok_or("Phoenix's window is gone")?;
    let (_, lines) = at_present(window, captures, &format!("{name}-present"))?;
    let after = below(&lines, line.rsplit(' ').next().unwrap_or_default())?;
    // OCR often reads a name's dot as `_`, so the whole card is kept: the
    // file's name, its size or a text file's first line.
    let card: Vec<&str> = after
        .iter()
        .map(|shown| shown.text.as_str())
        .take_while(|text| !squeezed(text).starts_with("message@"))
        .collect();
    if card.is_empty() {
        return Err("no file is shown under the line".into());
    }
    Ok(card.join(" "))
}

/// Clicks the button labelled `label` beside the row titled `row` on the
/// open page, scrolling down to it if need be.
pub(crate) fn press_in_row(window: HWND, captures: &Path, row: &str, label: &str, name: &str) -> Result {
    for attempt in 0..8 {
        let capture = screen::capture(window)?;
        capture.save(&captures.join(format!("{name}.bmp")));
        let lines = screen::read_text(&capture)?;
        if let Some(title) = lines.iter().find(|line| line.text == row) {
            // Right of the title, which may read as the button does ("Remove").
            let in_row = |line: &&screen::Line| {
                line.text == label && line.x > title.right && (line.center().1 - title.center().1).abs() < 30
            };
            // OCR may miss a short label alone on a button ("Reset"), which
            // it reads at twice the size, without what is behind the page.
            let mut button = lines.iter().filter(in_row).max_by_key(|line| line.x).cloned();
            if button.is_none() {
                let (_, y) = title.center();
                let band = read_enlarged(&capture, (title.right, y - 40, capture.width.min(title.x + 720), y + 40))?;
                button = band.iter().filter(in_row).max_by_key(|line| line.x).cloned();
            }
            let button = button.ok_or_else(|| format!("the \"{row}\" row has no {label} button; see {name}.bmp"))?;
            let (x, y) = button.center();
            screen::click(window, x, y);
            return Ok(());
        }
        // Down first, then back up past where it started.
        if attempt < 7 {
            let notches = if attempt < 3 { -3 } else { 3 };
            screen::scroll(window, capture.width * 2 / 3, capture.height / 2, notches);
            thread::sleep(Duration::from_millis(700));
        }
    }
    Err(format!("the page has no \"{row}\" row; see {name}.bmp"))
}

/// Waits up to 15 seconds for the open page to read as `test` accepts.
fn wait_for_page(window: HWND, captures: &Path, name: &str, test: impl Fn(&[screen::Line]) -> bool) -> Result {
    let deadline = Instant::now() + Duration::from_secs(15);
    loop {
        let capture = screen::capture(window)?;
        capture.save(&captures.join(format!("{name}.bmp")));
        if test(&screen::read_text(&capture)?) {
            return Ok(());
        }
        if Instant::now() > deadline {
            return Err(format!("the page did not change as expected; see {name}.bmp"));
        }
        thread::sleep(Duration::from_millis(500));
    }
}

/// Puts the test conversation's other side on the list `row` of `plugin`'s
/// page from its dropdown, takes them off with their chip, and puts them on
/// again with `item` on their own menu. The log says `on` when they are on
/// the list and `off` when nobody is, with a count of what it said before.
fn list_the_test_user(phoenix: &Phoenix, captures: &Path, plugin: &str, row: &str, item: &str, (on, off): (&str, &str), name: &str) -> Result {
    let person = crate::live::CONVERSATION;
    let said = |text: &str| phoenix.log().matches(text).count();
    // Who the account knows arrives once Discord is connected.
    account_id(phoenix)?;
    let window = screen::find_window(phoenix.pid).ok_or("Phoenix has no window")?;
    crate::e2e::plugin_page(phoenix, window, captures, plugin, |shown| shown == row, &format!("{name}-page"))?;
    let before = said(on);
    crate::e2e::choose_in_row(phoenix, window, captures, row, person, person, &format!("{name}-pick"))?;
    phoenix.wait_for_log(on, before + 1, Duration::from_secs(15))?;
    thread::sleep(Duration::from_secs(1));
    let lines = crate::e2e::read_page(phoenix, window, captures, &format!("{name}-picked"))?;
    let heading = lines.iter().find(|line| line.text == row).ok_or("the list's row is gone")?;
    let chip = lines
        .iter()
        .filter(|line| line.y > heading.bottom && line.y < heading.bottom + 90 && line.text.starts_with(person))
        .min_by_key(|line| line.y)
        .ok_or_else(|| format!("{person} is not shown on the list; see {name}-picked.bmp"))?;
    let before = said(off);
    let (x, y) = chip.center();
    screen::click(window, x, y);
    phoenix.wait_for_log(off, before + 1, Duration::from_secs(15))?;
    screen::press_escape(window);
    thread::sleep(Duration::from_secs(2));
    let (window, _) = crate::live::open_conversation(phoenix, captures, name)?;
    let mute = format!("Mute @{person}");
    let menu = MenuOn { window, row: person, confirm: Some(&mute) };
    let before = said(on);
    click_in_menu(window, captures, &format!("{name}-listed"), menu.at()?, menu.confirm, item)?;
    phoenix.wait_for_log(on, before + 1, Duration::from_secs(15))?;
    // Ticked now, for looking at.
    open_menu(window, captures, &format!("{name}-ticked"), menu.at()?, &[Some(item)])?;
    screen::press_escape(window);
    Ok(())
}

/// Silences the test user from the page and from their menu.
fn silence_the_test_user(phoenix: &Phoenix, captures: &Path) -> Result {
    let said = ("a plugin set notification rules: 1 silenced users", "a plugin set notification rules: 0 silenced users");
    list_the_test_user(phoenix, captures, "SilenceUsers", "People", "Never Ping Me", said, "silence")
}

/// Ignores the test user's calls, the same ways, and waits for the host to
/// take the rule each time.
fn ignore_the_test_users_calls(phoenix: &Phoenix, captures: &Path) -> Result {
    list_the_test_user(phoenix, captures, "IgnoreCalls", "Calls from", "Ignore Calls", ("calls ignored from 1", "calls ignored from 0"), "ignore-calls")
}

/// Waits for the DM list to hide both of the test account's counts, and
/// checks no number shows beside Friends or Message Requests.
fn no_counts_beside_friends(phoenix: &Phoenix, captures: &Path) -> Result {
    phoenix.wait_for_log("pending friend requests", 1, Duration::from_secs(60))?;
    phoenix.wait_for_log("message requests", 1, Duration::from_secs(30))?;
    // The badges fade out.
    thread::sleep(Duration::from_secs(2));
    let window = screen::find_window(phoenix.pid).ok_or("Phoenix has no window")?;
    let capture = screen::capture(window)?;
    let path = captures.join("dm-list.bmp");
    capture.save(&path);
    let lines = screen::read_text(&capture)?;
    let side = capture.list_end();
    let friends = lines
        .iter()
        .find(|line| line.text == "Friends" && line.x < side)
        .ok_or_else(|| format!("no Friends row in the DM list; see {}", path.display()))?;
    for row in [Some(friends), lines.iter().find(|line| line.text == "Message Requests" && line.x < side)].into_iter().flatten() {
        let count = lines.iter().find(|line| {
            line.x > row.right
                && line.x < side
                && (line.center().1 - row.center().1).abs() < 20
                && line.text.chars().all(|c| c.is_ascii_digit())
        });
        if let Some(count) = count {
            return Err(format!("{} still shows {}; see {}", row.text, count.text, path.display()));
        }
    }
    Ok(())
}

/// Opens OnePingPerDM's page.
fn show_the_ping_page(phoenix: &Phoenix, captures: &Path) -> Result {
    let window = screen::find_window(phoenix.pid).ok_or("Phoenix has no window")?;
    crate::e2e::plugin_page(phoenix, window, captures, "OnePingPerDM", |text| text == "Group DMs", "one-ping-page")?;
    Ok(())
}

/// Opens VoiceChannelLog's page once voice changes arrive, and checks it
/// lists them.
fn show_the_voice_log(phoenix: &Phoenix, captures: &Path) -> Result {
    phoenix.wait_for_log("logging voice changes", 1, Duration::from_secs(240))?;
    // The page is drawn again two seconds after a change.
    thread::sleep(Duration::from_secs(5));
    let window = screen::find_window(phoenix.pid).ok_or("Phoenix has no window")?;
    crate::e2e::plugin_page(phoenix, window, captures, "VoiceChannelLog", |text| text == "Recent", "voice-log-page")?;
    Ok(())
}

/// Sends a time in backticks and checks it went as a timestamp, which
/// Discord shows in the viewer's own clock rather than as written.
fn send_a_time(phoenix: &Phoenix, captures: &Path) -> Result {
    let (line, lines) = send_a_line(phoenix, captures, "time", "time check `9:05 pm`")?;
    let shown = stamped_line(&lines, &line)?;
    if shown.contains("9:05 pm") || shown.contains('`') {
        return Err(format!("the sent line reads \"{shown}\", with the time as written"));
    }
    if !shown.contains("21:05") && !shown.contains("9:05 PM") {
        return Err(format!("the sent line reads \"{shown}\", without the time"));
    }
    insert_a_timestamp(phoenix, captures)
}

/// Text read from the message box without the caret after it, which OCR
/// may read as an "l", "I" or "|" at the end.
fn caret_dropped(text: &str) -> String {
    match text.strip_suffix(['l', 'I', '|']) {
        Some(kept) if kept.ends_with("ago") => kept.to_owned(),
        _ => text.to_owned(),
    }
}

/// Clicks SendTimestamps' button beside the message box, asks for the time
/// now, picks Relative, and checks that the message box then holds a
/// timestamp, typed in where the button had taken the focus. Clears it
/// again.
fn insert_a_timestamp(phoenix: &Phoenix, captures: &Path) -> Result {
    const WHEN: &str = "When? Such as 18:30 or tomorrow 9:00";
    const TITLE: &str = "Timestamp";
    let window = screen::find_window(phoenix.pid).ok_or("Phoenix's window is gone")?;
    let (field, x) = crate::live::lock(&screen::capture(window)?)?;
    let y = field.center().1;
    screen::click(window, x, y);
    // Nothing typed is the time now.
    let (dialog, _) = plugin_window(phoenix, captures, WHEN, "timestamp-when")?;
    press(phoenix, dialog, WHEN, "Next")?;
    let (dialog, lines) = plugin_window(phoenix, captures, TITLE, "timestamp-window")?;
    if !lines.iter().any(|line| line.text.contains("their own time")) {
        let read: Vec<&str> = lines.iter().map(|line| line.text.as_str()).collect();
        return Err(format!("the window reads {read:?}"));
    }
    in_other_sizes(window, dialog, captures, "timestamp-window", &["Time", "Date", "Date and time", "Relative"])?;
    press(phoenix, dialog, TITLE, "Relative")?;
    phoenix.wait_for_log("put a timestamp in the message box", 1, Duration::from_secs(5))?;
    thread::sleep(Duration::from_secs(1));
    let typed = screen::capture(window)?;
    typed.save(&captures.join("timestamp-typed.bmp"));
    // Only the message box: the account's name is on the same row.
    let in_the_box: String = screen::read_text(&typed)?
        .into_iter()
        .filter(|line| (line.y - y).abs() < 30 && line.x >= field.x - 10 && line.x < x - 40)
        .map(|line| line.text)
        .collect();
    // The caret after the text may be read as a letter ("agol").
    let in_the_box = caret_dropped(&squeezed(&in_the_box));
    // The message box shows a relative timestamp as it will read, such as
    // "3 seconds ago". The focus press's letter must not be left before it.
    if !in_the_box.ends_with("ago") || in_the_box.contains('q') {
        return Err(format!("the message box reads {in_the_box:?}, not the timestamp alone"));
    }
    let placeholder = format!("message@{}", crate::live::CONVERSATION.to_lowercase());
    let empty = |name: &str| -> Result<bool> {
        thread::sleep(Duration::from_secs(1));
        let capture = screen::capture(window)?;
        capture.save(&captures.join(format!("{name}.bmp")));
        Ok(screen::read_text(&capture)?.iter().any(|line| squeezed(&line.text).contains(&placeholder)))
    };
    // The cursor is after the timestamp, which one Backspace may take as a
    // whole, or one character at a time: `<t:`, ten digits and `:R>`.
    screen::press_backspace(window, 1);
    if !empty("timestamp-cleared")? {
        screen::press_backspace(window, 15);
        if !empty("timestamp-cleared")? {
            return Err("the message box was not empty again; see timestamp-cleared.bmp".into());
        }
    }
    // A click beside the window closes it, as it does one of Discord's own
    // dialogs, and nothing is put in the message box.
    screen::click(window, x, y);
    let (dialog, _) = plugin_window(phoenix, captures, WHEN, "timestamp-when-2")?;
    ended(phoenix, dialog, WHEN, "a click beside it", || {
        screen::click_surface(window, field.x + 10, y);
    })?;
    if phoenix.log().matches("put a timestamp in the message box").count() != 1 {
        return Err("a timestamp was put in the message box by a window that was only closed".into());
    }
    // Again with the message box holding the focus and some text: the
    // timestamp follows the text, and none of it is lost.
    screen::click(window, field.x + 10, y);
    thread::sleep(Duration::from_secs(1));
    screen::type_text(window, "abc ");
    thread::sleep(Duration::from_secs(1));
    screen::click(window, x, y);
    let (dialog, _) = plugin_window(phoenix, captures, WHEN, "timestamp-when-3")?;
    edit_in_plugin_window(phoenix, dialog, "tomorrow 18:30")?;
    ended(phoenix, dialog, WHEN, "Enter", || screen::press_enter(dialog))?;
    let (dialog, lines) = plugin_window(phoenix, captures, TITLE, "timestamp-window-3")?;
    if !lines.iter().any(|line| squeezed(&line.text).contains("18:30")) {
        let read: Vec<&str> = lines.iter().map(|line| line.text.as_str()).collect();
        return Err(format!("the window reads {read:?}, not the time typed"));
    }
    press(phoenix, dialog, TITLE, "Time")?;
    phoenix.wait_for_log("put a timestamp in the message box", 2, Duration::from_secs(5))?;
    thread::sleep(Duration::from_secs(1));
    let typed = screen::capture(window)?;
    typed.save(&captures.join("timestamp-typed-2.bmp"));
    // Enlarged: the line under a misspelt word has OCR drop the word.
    let in_the_box: String = screen::read_text_in(&typed, (field.x - 10, y - 20, x - 40, y + 20), 3)?
        .into_iter()
        .map(|line| line.text)
        .collect();
    let in_the_box = squeezed(&in_the_box);
    // A short time, such as "14:05", after the text.
    if !in_the_box.starts_with("abc") || !in_the_box.contains(':') || in_the_box.contains('q') {
        return Err(format!("the message box reads {in_the_box:?}, not the text and then the time"));
    }
    // The text, and the timestamp as one chip or as its sixteen characters.
    screen::press_backspace(window, 20);
    if !empty("timestamp-cleared-2")? {
        return Err("the message box was not empty again; see timestamp-cleared-2.bmp".into());
    }
    Ok(())
}

/// In the open @Protonn DM, clicks the message box and opens the editor of
/// the account's last message with the Up arrow, checking that it holds
/// `stamp`: other checks may send in the same DM, and their messages are
/// never changed.
fn edit_the_last_message(window: HWND, captures: &Path, name: &str, stamp: &str) -> Result {
    // With the conversation already open, its row keeps the focus: the Up
    // arrow would move along the DM list.
    let placeholder = format!("message@{}", crate::live::CONVERSATION.to_lowercase());
    let opened = screen::capture(window)?;
    let field = screen::read_text(&opened)?
        .into_iter()
        .find(|line| line.text.to_lowercase().split_whitespace().collect::<String>().contains(&placeholder))
        .ok_or("the message box is not shown")?;
    let (x, y) = field.center();
    screen::click(window, x, y);
    thread::sleep(Duration::from_secs(1));
    screen::press_up(window);
    thread::sleep(Duration::from_secs(2));
    let editing = screen::capture(window)?;
    editing.save(&captures.join(format!("{name}-editing.bmp")));
    // "escape to cancel • enter to save", under the editor.
    let lines = screen::read_text(&editing)?;
    let Some(hint) = lines.iter().find(|line| line.text.contains("to cancel") || line.text.contains("to save")) else {
        return Err(format!("the last message's editor did not open; see {name}-editing.bmp"));
    };
    // The editor's text is just above its hint; the messages before it are
    // further up.
    let editor = lines.iter().filter(|line| line.y < hint.y && hint.y - line.y < 70);
    if !editor.into_iter().any(|line| line.text.contains(stamp)) {
        screen::press_escape(window);
        return Err(format!("the last message is not this check's: another was sent since; see {name}-editing.bmp"));
    }
    Ok(())
}

/// Sends a line in the @Protonn DM, edits it, then deletes it, and checks
/// that MessageLogger kept what it said each time.
fn edit_and_delete_a_line(phoenix: &Phoenix, captures: &Path) -> Result {
    // Each step goes on in the same window at once, so another check's line
    // is less likely to come in between.
    let window = open_the_test_dm(phoenix, captures, "logger")?;
    let (line, lines) = send_another(window, captures, "logger", "logger check")?;
    stamped_line(&lines, &line)?;
    let length = line.chars().count();
    let stamp = line.rsplit(' ').next().unwrap_or_default();

    edit_the_last_message(window, captures, "logger-edit", stamp)?;
    screen::type_text(window, " edited");
    thread::sleep(Duration::from_millis(800));
    screen::press_enter(window);
    thread::sleep(Duration::from_secs(2));
    screen::capture(window)?.save(&captures.join("logger-edited.bmp"));

    // An editor emptied and saved asks whether to delete the message.
    edit_the_last_message(window, captures, "logger-delete", stamp)?;
    let edited = format!("logged an edited message ({length} characters before)");
    if let Err(error) = phoenix.wait_for_log(&edited, 1, Duration::from_secs(30)) {
        screen::press_escape(window);
        return Err(error);
    }
    screen::press_backspace(window, length + 20);
    thread::sleep(Duration::from_secs(1));
    screen::press_enter(window);
    thread::sleep(Duration::from_secs(2));
    let asking = screen::capture(window)?;
    asking.save(&captures.join("logger-asking.bmp"));
    // Its Delete button, under the message it shows.
    let lines = screen::read_text(&asking)?;
    let button = lines.iter().filter(|shown| shown.text.trim() == "Delete").max_by_key(|shown| shown.y);
    let (x, y) = button.ok_or("Phoenix did not ask whether to delete the message; see logger-asking.bmp")?.center();
    screen::click(window, x, y);
    let deleted = format!("logged a deleted message ({} characters)", length + " edited".len());
    let waited = phoenix.wait_for_log(&deleted, 1, Duration::from_secs(30));
    screen::capture(window)?.save(&captures.join("logger-deleted.bmp"));
    waited?;

    // Both are listed on the plugin's page, newest first, each with a tag.
    // The options under them are for "Deleted messages" and "Edited
    // messages".
    let tagged = |text: &str, tag: &str| text.contains(tag) && !text.contains("messages");
    crate::e2e::plugin_page(phoenix, window, captures, "MessageLogger", |text| tagged(text, "Deleted"), "logger-page")?;
    let lines = crate::e2e::read_page(phoenix, window, captures, "logger-page")?;
    let row = |tag: &str| lines.iter().filter(|shown| tagged(&shown.text, tag)).map(|shown| shown.y).min();
    match (row("Deleted"), row("Edited")) {
        (Some(deleted), Some(edited)) if deleted < edited => {}
        _ => return Err("the page does not list the deleted message above the edited one; see logger-page.bmp".into()),
    }
    // A line may have been read twice, so its height counts.
    let mut said: Vec<i32> = lines.iter().filter(|shown| shown.text.contains(stamp)).map(|shown| shown.y).collect();
    said.sort_unstable();
    said.dedup_by(|a, b| *a - *b < 10);
    if said.len() < 2 {
        return Err("the page does not show what the line said twice; see logger-page.bmp".into());
    }
    Ok(())
}

/// The share of the area around a composer button drawn in its active
/// green.
fn green_around(capture: &screen::Capture, x: i32, y: i32) -> f64 {
    let mut green = 0;
    let mut all = 0;
    for py in y - 10..=y + 10 {
        for px in x - 10..=x + 10 {
            let [r, g, b] = capture.pixel(px, py);
            all += 1;
            green += i32::from(g > r.saturating_add(40) && g > b.saturating_add(40));
        }
    }
    f64::from(green) / f64::from(all)
}

/// Turns silent sending on with the composer button, sends a line, and
/// checks that the button turned itself off once it was sent.
fn send_silently(phoenix: &Phoenix, captures: &Path) -> Result {
    let window = open_the_test_dm(phoenix, captures, "silent")?;
    let before = screen::capture(window)?;
    let (field, x) = crate::live::lock(&before)?;
    let y = field.center().1;
    if green_around(&before, x, y) > 0.05 {
        return Err("the silent button starts on".into());
    }
    screen::click(window, x, y);
    thread::sleep(Duration::from_secs(2));
    let on = screen::capture(window)?;
    on.save(&captures.join("silent-on.bmp"));
    if green_around(&on, x, y) < 0.05 {
        return Err("the silent button did not turn on".into());
    }
    let stamp = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |time| time.as_secs());
    let line = format!("silent check {stamp}");
    // The click moved the focus to the button.
    screen::click(window, field.center().0, y);
    thread::sleep(Duration::from_secs(1));
    screen::type_text(window, &line);
    thread::sleep(Duration::from_secs(1));
    screen::press_enter(window);
    thread::sleep(Duration::from_secs(12));
    let sent = screen::capture(window)?;
    sent.save(&captures.join("silent-sent.bmp"));
    let lines = screen::read_text(&sent)?;
    if !lines.iter().any(|shown| shown.text.contains(&line)) {
        return Err(format!("\"{line}\" is not shown as sent"));
    }
    if lines.iter().any(|shown| shown.text.contains("could not be delivered")) {
        return Err("the silent message could not be delivered".into());
    }
    if green_around(&sent, x, y) > 0.05 {
        return Err("the silent button stayed on after sending".into());
    }
    Ok(())
}

/// Sends a line with Signature on and checks that the signature follows it.
fn send_with_a_signature(phoenix: &Phoenix, captures: &Path) -> Result {
    let (line, lines) = send_a_line(phoenix, captures, "signature", "signature check")?;
    if lines.iter().any(|line| line.text.contains("could not be delivered")) {
        return Err("the signed message could not be delivered".into());
    }
    let after = below(&lines, &line)?;
    match after.first() {
        Some(next) if next.text.contains("a chronic discord user") => Ok(()),
        next => Err(format!("the line after the sent one reads {:?}, not the signature", next.map(|line| &line.text))),
    }
}

/// `text` without spaces, in lower case: OCR splits and joins words.
fn squeezed(text: &str) -> String {
    text.split_whitespace().collect::<String>().to_lowercase()
}

/// Sends a line in the @Protonn DM, opens its menu with a right-click and
/// clicks `item` on it. Returns the sent line.
fn pick_from_a_message_menu(phoenix: &Phoenix, captures: &Path, name: &str, text: &str, item: &str) -> Result<String> {
    let (line, lines) = send_a_line(phoenix, captures, name, text)?;
    let window = screen::find_window(phoenix.pid).ok_or("Phoenix's window is gone")?;
    pick_from_the_menu(window, captures, name, &line, &lines, item)?;
    Ok(line)
}

/// Opens the menu of the sent `line`, shown in `lines`, with a right-click
/// and clicks `item` on it.
fn pick_from_the_menu(window: HWND, captures: &Path, name: &str, line: &str, lines: &[screen::Line], item: &str) -> Result {
    let stamp = line.rsplit(' ').next().unwrap_or_default();
    let sent = lines
        .iter()
        .filter(|shown| shown.text.contains(stamp))
        .max_by_key(|shown| shown.y)
        .ok_or_else(|| format!("\"{line}\" is not shown as sent"))?;
    click_in_menu(window, captures, name, sent.center(), None, item)
}

/// Opens the menu of what is drawn at `(x, y)` with a right-click and
/// clicks `item` on it.
fn pick_from_the_menu_at(window: HWND, captures: &Path, name: &str, at: (i32, i32), item: &str) -> Result {
    click_in_menu(window, captures, name, at, None, item)
}

/// Right-clicks `at` and clicks `item` on the menu that opens, if it reads
/// `confirm`, saving captures of the menu and of what followed.
pub(crate) fn click_in_menu(window: HWND, captures: &Path, name: &str, at: (i32, i32), confirm: Option<&str>, item: &str) -> Result {
    let shown = open_menu(window, captures, name, at, &[Some(item), confirm])?;
    if let Some(confirm) = confirm
        && !menu_has(&shown, confirm)
    {
        screen::press_escape(window);
        return Err(format!("the menu opened is not the one that reads \"{confirm}\"; see {name}-menu.bmp"));
    }
    click_item(window, captures, name, &shown, item)
}

/// Whether a menu's reading has `text` on it.
fn menu_has(shown: &[screen::Line], text: &str) -> bool {
    shown.iter().any(|line| squeezed(&line.text).contains(&squeezed(text)))
}

/// Right-clicks `at`, saves the menu that opens as `{name}-menu.bmp` and
/// returns its reading, which has each of `wanted` as an item if the menu
/// does.
fn open_menu(window: HWND, captures: &Path, name: &str, (x, y): (i32, i32), wanted: &[Option<&str>]) -> Result<Vec<screen::Line>> {
    screen::right_click(window, x, y);
    thread::sleep(Duration::from_secs(2));
    let menu = screen::capture(window)?;
    menu.save(&captures.join(format!("{name}-menu.bmp")));
    let mut shown = screen::read_text(&menu)?;
    // A whole window's reading sometimes misses a short menu's items: the
    // menu is read again, larger, right of the click and then left of it
    // (where a menu opens near the window's edge). Each must be read as an
    // item, not only inside a longer one: "Repeat" in "Repeat and Reply".
    for area in [(x - 40, y - 220, x + 360, y + 220), (x - 360, y - 220, x + 40, y + 220)] {
        if wanted.iter().flatten().any(|text| menu_entry(&shown, text).is_none()) {
            shown.extend(read_enlarged(&menu, area)?);
        }
    }
    // Without what the menu is drawn over, left of it, and larger still.
    if wanted.iter().flatten().any(|text| menu_entry(&shown, text).is_none()) {
        shown.extend(screen::read_text_in(&menu, (x, y - 220, x + 360, y + 220), 3)?);
    }
    if wanted.iter().flatten().any(|text| menu_entry(&shown, text).is_none()) {
        shown.extend(open_more(window, captures, name, &shown)?);
    }
    Ok(shown)
}

/// Opens the submenu the host puts a menu's rarer items in, if the menu,
/// which reads `shown`, has one, and returns the reading of both.
fn open_more(window: HWND, captures: &Path, name: &str, shown: &[screen::Line]) -> Result<Vec<screen::Line>> {
    let Some(more) = menu_entry(shown, "More").or_else(|| menu_entry(shown, "Message")) else { return Ok(Vec::new()) };
    let (x, y) = more.center();
    screen::click(window, x, y);
    thread::sleep(Duration::from_secs(1));
    let opened = screen::capture(window)?;
    opened.save(&captures.join(format!("{name}-more.bmp")));
    screen::read_text(&opened)
}

/// The text of an area of `capture` (left, top, right, bottom), read at
/// twice its size, in the capture's coordinates.
fn read_enlarged(capture: &screen::Capture, (left, top, right, bottom): (i32, i32, i32, i32)) -> Result<Vec<screen::Line>> {
    let left = left.clamp(0, capture.width - 1);
    let top = top.clamp(0, capture.height - 1);
    let right = right.clamp(left + 1, capture.width);
    let bottom = bottom.clamp(top + 1, capture.height);
    let (width, height) = (right - left, bottom - top);
    let mut pixels = Vec::with_capacity((width * height * 16) as usize);
    for y in 0..height * 2 {
        for x in 0..width * 2 {
            let at = (((top + y / 2) * capture.width + left + x / 2) * 4) as usize;
            pixels.extend_from_slice(&capture.pixels[at..at + 4]);
        }
    }
    let enlarged = screen::Capture { width: width * 2, height: height * 2, pixels };
    Ok(screen::read_text(&enlarged)?
        .into_iter()
        .map(|line| screen::Line {
            x: left + line.x / 2,
            y: top + line.y / 2,
            right: left + line.right / 2,
            bottom: top + line.bottom / 2,
            ..line
        })
        .collect())
}

/// The line of an open menu, which reads `shown`, that is `item`.
fn menu_entry(shown: &[screen::Line], item: &str) -> Option<screen::Line> {
    // The item's icon is sometimes read as a letter or two before it, and a
    // submenu's arrow as a sign after it.
    let wanted = squeezed(item);
    let is_item = |text: &str| {
        let text = squeezed(text);
        let text = text.trim_end_matches(|character: char| !character.is_alphanumeric());
        text.ends_with(&wanted) && text.len() <= wanted.len() + 2
    };
    // An exact reading first, so "Suppress Embeds" is not taken for
    // "Unsuppress Embeds".
    let exact = shown.iter().find(|shown| squeezed(&shown.text) == wanted);
    // Last, the item read as the end of a line with text left of the menu
    // ("Message Copy Role Color"): its part of the line is clicked.
    let suffix = format!(" {}", item.to_lowercase());
    let joined = || {
        shown.iter().find(|shown| shown.text.to_lowercase().ends_with(&suffix)).map(|line| {
            let share = item.len() as i32 * (line.right - line.x) / line.text.len().max(1) as i32;
            screen::Line { x: line.right - share, ..line.clone() }
        })
    };
    exact.cloned().or_else(|| shown.iter().find(|shown| is_item(&shown.text)).cloned()).or_else(joined)
}

/// Clicks `item` on the open menu, which reads `shown`, and saves a
/// capture of what followed.
fn click_item(window: HWND, captures: &Path, name: &str, shown: &[screen::Line], item: &str) -> Result {
    let Some(entry) = menu_entry(shown, item) else {
        let read: Vec<&str> = shown.iter().map(|shown| shown.text.as_str()).collect();
        screen::press_escape(window);
        return Err(format!("the menu has no \"{item}\"; the window reads {read:?}"));
    };
    let (x, y) = entry.center();
    screen::click(window, x, y);
    thread::sleep(Duration::from_secs(2));
    screen::capture(window)?.save(&captures.join(format!("{name}-clicked.bmp")));
    Ok(())
}

/// Right-clicks the lowest shown line holding `stamp` and picks `item` from
/// its menu.
fn pick_on_a_shown_line(window: HWND, captures: &Path, name: &str, stamp: &str, item: &str) -> Result {
    let lines = screen::read_text(&screen::capture(window)?)?;
    pick_from_the_menu(window, captures, name, stamp, &lines, item)
}

/// Hides a sent line from its menu and checks it is gone while the chat is
/// still shown.
fn hide_a_message(phoenix: &Phoenix, captures: &Path) -> Result {
    let line = pick_from_a_message_menu(phoenix, captures, "hide", "hide message check", "Hide Message")?;
    let window = screen::find_window(phoenix.pid).ok_or("Phoenix's window is gone")?;
    thread::sleep(Duration::from_secs(3));
    let capture = screen::capture(window)?;
    capture.save(&captures.join("hide-after.bmp"));
    let lines = screen::read_text(&capture)?;
    let placeholder = format!("message@{}", crate::live::CONVERSATION.to_lowercase());
    if !lines.iter().any(|shown| squeezed(&shown.text).contains(&placeholder)) {
        return Err("the conversation is no longer shown; see hide-after.bmp".into());
    }
    match stamped_line(&lines, &line) {
        Ok(shown) => Err(format!("the hidden line is still shown: \"{shown}\"")),
        Err(_) => Ok(()),
    }
}

/// Sends a line with a spoiler, reveals it from its menu and checks its
/// text can be read.
fn reveal_a_spoiler(phoenix: &Phoenix, captures: &Path) -> Result {
    const SECRET: &str = "spoilersecret";
    let (line, lines) = send_a_line(phoenix, captures, "spoiler", &format!("spoiler check ||{SECRET}||"))?;
    if lines.iter().any(|shown| shown.text.contains(SECRET)) {
        return Err("the spoiler can be read before it is revealed; see spoiler-sent.bmp".into());
    }
    let window = screen::find_window(phoenix.pid).ok_or("Phoenix's window is gone")?;
    pick_from_the_menu(window, captures, "spoiler", &line, &lines, "Reveal Spoilers")?;
    let stamp = line.rsplit(' ').next().unwrap_or_default();
    let revealed = format!("spoiler check {SECRET} {stamp}");
    capture_until(window, captures, "spoiler-revealed", |capture| {
        screen::read_text(capture).is_ok_and(|lines| lines.iter().any(|shown| shown.text.contains(&revealed)))
    })?;
    Ok(())
}

/// The share of the band of `height` pixels under `top`, from `left` to the
/// window's right edge, drawn in the blurple of Discord's first default
/// avatar.
fn blurple_under(capture: &screen::Capture, left: i32, top: i32, height: i32) -> f64 {
    let mut blurple = 0u32;
    let mut all = 0u32;
    for y in (top..(top + height).min(capture.height)).step_by(2) {
        for x in (left.max(0)..capture.width).step_by(2) {
            let [r, g, b] = capture.pixel(x, y);
            all += 1;
            blurple += u32::from(r.abs_diff(88) < 30 && g.abs_diff(101) < 30 && b > 200);
        }
    }
    f64::from(blurple) / f64::from(all.max(1))
}

/// A capture of the window saved as `name`, and what it reads, with the
/// chat at its newest messages: an image loading under the last one can
/// leave Phoenix showing older ones.
fn at_present(window: HWND, captures: &Path, name: &str) -> Result<(screen::Capture, Vec<screen::Line>)> {
    let capture = screen::capture(window)?;
    let lines = screen::read_text(&capture)?;
    // The bar reads "You're Viewing Older Messages", with the Jump to Present
    // button to its right, which OCR may read with it, alone, or not at all.
    let button = lines.iter().find_map(|shown| {
        let text = squeezed(&shown.text);
        let (_, y) = shown.center();
        if text.ends_with("jumptopresent") {
            Some((shown.right - 60, y))
        } else if text.contains("oldermessages") {
            Some((shown.right + 70, y))
        } else {
            None
        }
    });
    let Some((x, y)) = button else {
        capture.save(&captures.join(format!("{name}.bmp")));
        return Ok((capture, lines));
    };
    capture.save(&captures.join(format!("{name}-older.bmp")));
    screen::click(window, x, y);
    thread::sleep(Duration::from_secs(3));
    let capture = screen::capture(window)?;
    capture.save(&captures.join(format!("{name}.bmp")));
    let lines = screen::read_text(&capture)?;
    Ok((capture, lines))
}

/// The blurple under the sent line that reads `stamp`, in a new capture
/// saved as `name`. Only the chat is measured, from the line's left edge:
/// the sidebar beside it can hold blurple of its own, such as a finished
/// quest's Claim Reward button.
fn media_under(window: HWND, captures: &Path, name: &str, stamp: &str) -> Result<(Vec<screen::Line>, f64)> {
    let (capture, lines) = at_present(window, captures, name)?;
    let sent = lines
        .iter()
        .filter(|shown| shown.text.contains(stamp))
        .max_by_key(|shown| shown.y)
        .ok_or_else(|| format!("the sent line is not shown; see {name}.bmp"))?;
    let share = blurple_under(&capture, sent.x - 10, sent.bottom, 260);
    Ok((lines, share))
}

/// Opens the menu of the sent `line`, shown in `lines`, checks it reads
/// each of `wanted` and none of `unwanted` (whole items: "Suppress Embeds"
/// is not "Unsuppress Embeds"), then clicks `click`, or closes it.
fn menu_reads(
    window: HWND,
    captures: &Path,
    name: &str,
    (line, lines): (&str, &[screen::Line]),
    wanted: &[&str],
    unwanted: &[&str],
    click: Option<&str>,
) -> Result {
    let stamp = line.rsplit(' ').next().unwrap_or_default();
    let sent = lines
        .iter()
        .filter(|shown| shown.text.contains(stamp))
        .max_by_key(|shown| shown.y)
        .ok_or_else(|| format!("\"{line}\" is not shown as sent"))?;
    let (x, y) = sent.center();
    screen::right_click(window, x, y);
    thread::sleep(Duration::from_secs(2));
    let menu = screen::capture(window)?;
    menu.save(&captures.join(format!("{name}-menu.bmp")));
    let mut shown = screen::read_text(&menu)?;
    shown.extend(open_more(window, captures, name, &shown)?);
    let items: Vec<String> = shown.iter().map(|shown| squeezed(&shown.text)).collect();
    let fail = |why: String| {
        screen::press_escape(window);
        thread::sleep(Duration::from_secs(1));
        Err(why)
    };
    if !items.iter().any(|text| text.contains("copytext")) {
        return fail(format!("the message's menu did not open; see {name}-menu.bmp"));
    }
    if let Some(missing) = wanted.iter().find(|item| !items.contains(&squeezed(item))) {
        return fail(format!("the menu has no {missing}; see {name}-menu.bmp"));
    }
    if let Some(extra) = unwanted.iter().find(|item| items.contains(&squeezed(item))) {
        return fail(format!("{extra} shows on a message it is not for; see {name}-menu.bmp"));
    }
    match click {
        Some(item) => click_item(window, captures, name, &shown, item),
        None => {
            screen::press_escape(window);
            thread::sleep(Duration::from_secs(1));
            Ok(())
        }
    }
}

/// Sends a line, jumps to the DM's first message from its menu and checks
/// the start of the conversation is shown, then jumps to the last message
/// from the menu of the first message and checks the line is back. The
/// start of the conversation is the account's own, so what is shown there
/// is neither kept nor printed: those steps read the window and save
/// nothing.
fn jump_to_first_and_last(phoenix: &Phoenix, captures: &Path) -> Result {
    let (line, lines) = send_a_line(phoenix, captures, "jump", "jump check")?;
    let window = screen::find_window(phoenix.pid).ok_or("Phoenix's window is gone")?;
    let stamp = line.rsplit(' ').next().unwrap_or_default().to_owned();
    let (x, y) = lines
        .iter()
        .filter(|shown| shown.text.contains(&stamp))
        .max_by_key(|shown| shown.y)
        .ok_or("the sent line is not shown")?
        .center();
    pick_quietly(window, &[(x, y)], "Jump to First Message")?;
    let deadline = Instant::now() + Duration::from_secs(20);
    let start = loop {
        thread::sleep(Duration::from_secs(1));
        let shown = screen::read_text(&screen::capture(window)?)?;
        if let Some(start) = shown.iter().find(|shown| squeezed(&shown.text).contains("beginningofyourdirectmessagehistory")) {
            if shown.iter().any(|shown| shown.text.contains(&stamp)) {
                return Err("the start of the conversation and the sent line are both shown".into());
            }
            let below: Vec<(i32, i32)> =
                shown.iter().filter(|line| line.y > start.y + 60 && line.x > 420).map(|line| line.center()).collect();
            break below;
        }
        if Instant::now() > deadline {
            return Err("the start of the conversation is not shown after Jump to First Message".into());
        }
    };
    println!("Jump to First Message showed the start of the conversation.");
    pick_quietly(window, &start, "Jump to Last Message")?;
    // Until the jump lands the window may still show the start, so only
    // the window showing the sent line again is saved.
    let deadline = Instant::now() + Duration::from_secs(20);
    loop {
        let capture = screen::capture(window)?;
        if screen::read_text(&capture).is_ok_and(|lines| lines.iter().any(|shown| shown.text.contains(&stamp))) {
            capture.save(&captures.join("jump-last-shown.bmp"));
            break;
        }
        if Instant::now() > deadline {
            return Err("the sent line is not shown after Jump to Last Message".into());
        }
        thread::sleep(Duration::from_millis(500));
    }
    println!("Jump to Last Message brought the sent line back.");
    Ok(())
}

/// Right-clicks the first of `places` whose menu is a message's and clicks
/// `item` on it, reading the window without saving or printing it.
fn pick_quietly(window: HWND, places: &[(i32, i32)], item: &str) -> Result {
    for &(x, y) in places.iter().take(6) {
        screen::right_click(window, x, y);
        thread::sleep(Duration::from_secs(2));
        let shown = screen::read_text(&screen::capture(window)?)?;
        if !shown.iter().any(|line| squeezed(&line.text).contains("copytext")) {
            screen::press_escape(window);
            thread::sleep(Duration::from_secs(1));
            continue;
        }
        // As `open_more`, saving nothing.
        let mut entry = menu_entry(&shown, item);
        if entry.is_none()
            && let Some(more) = menu_entry(&shown, "More")
        {
            let (x, y) = more.center();
            screen::click(window, x, y);
            thread::sleep(Duration::from_secs(1));
            entry = menu_entry(&screen::read_text(&screen::capture(window)?)?, item);
        }
        let Some(entry) = entry else {
            screen::press_escape(window);
            return Err(format!("a message's menu has no \"{item}\""));
        };
        let (x, y) = entry.center();
        screen::click(window, x, y);
        thread::sleep(Duration::from_secs(2));
        return Ok(());
    }
    Err(format!("no message's menu opened to pick \"{item}\" from"))
}

/// Right-clicks a message's text near the middle of the chat that `lines`
/// shows and clicks `item` on its menu.
fn pick_from_a_shown_message(window: HWND, captures: &Path, name: &str, lines: &[screen::Line], item: &str) -> Result {
    let composer = lines.iter().filter(|shown| squeezed(&shown.text).contains("message@")).map(|shown| shown.y).max().unwrap_or(900);
    let mut candidates: Vec<&screen::Line> = lines
        .iter()
        .filter(|shown| shown.x > 420 && shown.y > 140 && shown.y < composer - 40 && shown.text.chars().filter(|c| c.is_alphabetic()).count() >= 6)
        .collect();
    candidates.sort_by_key(|shown| (shown.y - (140 + composer) / 2).abs());
    let mut picked = Err(format!("no message is shown to open a menu on; see {name}-menu.bmp"));
    for shown in candidates.into_iter().take(4) {
        picked = click_in_menu(window, captures, name, shown.center(), Some("Copy Text"), item);
        if picked.is_ok() {
            break;
        }
    }
    picked
}

/// Sends a line, scrolls up, picks Jump to Their Last Message on a message
/// shown there and checks the chat moved back to the line: every message in
/// the test DM is the account's.
fn jump_to_a_last_message(phoenix: &Phoenix, captures: &Path) -> Result {
    let (line, _) = send_a_line(phoenix, captures, "last-active", "last active check")?;
    let window = screen::find_window(phoenix.pid).ok_or("Phoenix's window is gone")?;
    let stamp = line.rsplit(' ').next().unwrap_or_default().to_owned();
    // Discord's search finds a message some seconds after it is sent.
    thread::sleep(Duration::from_secs(15));
    for _ in 0..3 {
        screen::scroll(window, 700, 600, 10);
        thread::sleep(Duration::from_millis(400));
    }
    thread::sleep(Duration::from_secs(3));
    let capture = screen::capture(window)?;
    capture.save(&captures.join("last-active-scrolled.bmp"));
    let scrolled = screen::read_text(&capture)?;
    if scrolled.iter().any(|shown| shown.text.contains(&stamp)) {
        return Err("the sent line is still shown after scrolling up; see last-active-scrolled.bmp".into());
    }
    pick_from_a_shown_message(window, captures, "last-active", &scrolled, "Jump to Their Last Message")?;
    capture_until(window, captures, "last-active-moved", |capture| {
        screen::read_text(capture).is_ok_and(|lines| lines.iter().any(|shown| shown.text.contains(&stamp)))
    })
    .map_err(|_| "the sent line is not shown after Jump to Their Last Message; see last-active-moved.bmp".to_owned())?;
    println!("Jump to Their Last Message moved the chat back to the line just sent.");
    Ok(())
}

/// Sends a line and a reply to it, then picks Jump to Reply on the line and
/// checks the reply is shown.
fn jump_to_a_reply(phoenix: &Phoenix, captures: &Path) -> Result {
    let (line, lines) = send_a_line(phoenix, captures, "find-reply", "find reply check")?;
    let window = screen::find_window(phoenix.pid).ok_or("Phoenix's window is gone")?;
    pick_from_the_menu(window, captures, "find-reply-reply", &line, &lines, "Reply")?;
    let (reply, replied) = send_another(window, captures, "find-reply-answer", "find reply answer")?;
    let reply_stamp = reply.rsplit(' ').next().unwrap_or_default().to_owned();
    // The highest line reading the stamp: the reply quotes it below.
    let stamp = line.rsplit(' ').next().unwrap_or_default();
    let original = replied
        .iter()
        .filter(|shown| shown.text.contains(stamp))
        .min_by_key(|shown| shown.y)
        .ok_or_else(|| format!("\"{line}\" is not shown as sent"))?;
    pick_from_the_menu_at(window, captures, "find-reply", original.center(), "Jump to Reply")?;
    capture_until(window, captures, "find-reply-shown", |capture| {
        screen::read_text(capture).is_ok_and(|lines| lines.iter().any(|shown| shown.text.contains(&reply_stamp)))
    })
    .map_err(|_| "the reply is not shown after Jump to Reply; see find-reply-shown.bmp".to_owned())?;
    Ok(())
}

/// Checks a line without a link offers neither item. Then sends a line
/// with an image link, checks its menu offers only Suppress Embeds, takes
/// its embed off and checks Discord took it off, then checks the menu
/// offers only Unsuppress Embeds, puts it back and checks it is shown.
fn suppress_and_unsuppress_embeds(phoenix: &Phoenix, captures: &Path) -> Result {
    const ITEMS: [&str; 2] = ["Suppress Embeds", "Unsuppress Embeds"];
    let window = open_the_test_dm(phoenix, captures, "embeds")?;
    // Both lines are sent first: once a menu closes, typing no longer
    // reaches the composer.
    let (plain, _) = send_another(window, captures, "embeds-plain", "embeds check without a link")?;
    let (line, _) = send_another(window, captures, "embeds", "embeds check https://cdn.discordapp.com/embed/avatars/0.png")?;
    let stamp = line.rsplit(' ').next().unwrap_or_default();
    let (lines, before) = media_under(window, captures, "embeds-shown", stamp)?;
    if before < 0.02 {
        return Err(format!("no embed is shown under the sent line ({:.1}%); see embeds-shown.bmp", before * 100.0));
    }
    menu_reads(window, captures, "embeds-plain", (&plain, &lines), &[], &ITEMS, None)?;
    menu_reads(window, captures, "embeds-suppress", (&line, &lines), &ITEMS[..1], &ITEMS[1..], Some(ITEMS[0]))?;
    thread::sleep(Duration::from_secs(4));
    let (lines, hidden) = media_under(window, captures, "embeds-suppressed", stamp)?;
    if hidden > before / 4.0 {
        return Err(format!("the embed is still shown ({:.1}%, was {:.1}%); see embeds-suppressed.bmp", hidden * 100.0, before * 100.0));
    }
    menu_reads(window, captures, "embeds-unsuppress", (&line, &lines), &ITEMS[1..], &ITEMS[..1], Some(ITEMS[1]))?;
    let deadline = Instant::now() + Duration::from_secs(20);
    let shown = loop {
        thread::sleep(Duration::from_secs(2));
        let (_, shown) = media_under(window, captures, "embeds-back", stamp)?;
        if shown >= before / 2.0 || Instant::now() > deadline {
            break shown;
        }
    };
    if shown < before / 2.0 {
        return Err(format!("the embed did not come back ({:.1}%, was {:.1}%); see embeds-back.bmp", shown * 100.0, before * 100.0));
    }
    println!("The embed under the line: {:.1}%, suppressed {:.1}%, back {:.1}%.", before * 100.0, hidden * 100.0, shown * 100.0);
    Ok(())
}

/// Sends a line with an image link, hides its media from its menu, checks
/// the image is gone, then shows it again and checks it is back.
fn hide_and_show_media(phoenix: &Phoenix, captures: &Path) -> Result {
    let window = open_the_test_dm(phoenix, captures, "media")?;
    let (line, _) = send_another(window, captures, "media", "hide media check https://cdn.discordapp.com/embed/avatars/0.png")?;
    let stamp = line.rsplit(' ').next().unwrap_or_default();
    let (lines, before) = media_under(window, captures, "media-shown", stamp)?;
    if before < 0.02 {
        return Err(format!("no image is shown under the sent line ({:.1}%); see media-shown.bmp", before * 100.0));
    }
    pick_from_the_menu(window, captures, "media-hide", &line, &lines, "Hide Media")?;
    thread::sleep(Duration::from_secs(2));
    let (lines, hidden) = media_under(window, captures, "media-hidden", stamp)?;
    if hidden > before / 4.0 {
        return Err(format!("the image is still shown ({:.1}%, was {:.1}%); see media-hidden.bmp", hidden * 100.0, before * 100.0));
    }
    match below(&lines, stamp)?.first() {
        Some(next) if next.text.contains("Media hidden") => {}
        next => return Err(format!("the line under the sent one reads {:?}, not \"Media hidden\"", next.map(|line| &line.text))),
    }
    pick_from_the_menu(window, captures, "media-show", &line, &lines, "Hide or Show Media")?;
    thread::sleep(Duration::from_secs(2));
    let (_, shown) = media_under(window, captures, "media-back", stamp)?;
    if shown < before / 2.0 {
        return Err(format!("the image did not come back ({:.1}%, was {:.1}%); see media-back.bmp", shown * 100.0, before * 100.0));
    }
    println!("The image under the line: {:.1}%, hidden {:.1}%, back {:.1}%.", before * 100.0, hidden * 100.0, shown * 100.0);
    Ok(())
}

/// Exports a sent line from its menu, saves it in the captures from the
/// Save As dialog, and checks the file holds the line.
fn export_a_message(phoenix: &Phoenix, captures: &Path) -> Result {
    let line = pick_from_a_message_menu(phoenix, captures, "export", "export check **bold**", "Export Message")?;
    let (dialog, _) = plugin_window(phoenix, captures, "Save As", "export-dialog")?;
    let Some(name_box) = screen::file_name_box(dialog) else {
        screen::press_button(dialog, "Cancel");
        return Err("the Save As dialog has no file name box; see export-dialog.bmp".into());
    };
    let suggested = screen::text_of(name_box);
    if !suggested.starts_with("message-") {
        screen::press_button(dialog, "Cancel");
        return Err(format!("the dialog suggests {suggested:?}, not the message's file"));
    }
    // Typed, as the user would: the dialog does not take a name only set
    // in the box. It must read as typed before it is saved, or the file
    // would land in a folder of the user's.
    let path = captures.join("exported.txt");
    let typed = path.display().to_string();
    screen::clear_text(name_box);
    screen::type_text(name_box, &typed);
    thread::sleep(Duration::from_secs(1));
    screen::capture(dialog)?.save(&captures.join("export-named.bmp"));
    if screen::text_of(name_box) != typed {
        screen::press_button(dialog, "Cancel");
        return Err("the file name did not take; cancelled. See export-named.bmp".into());
    }
    screen::press_enter(name_box);
    let deadline = Instant::now() + Duration::from_secs(10);
    let text = loop {
        match std::fs::read_to_string(&path) {
            Ok(text) => break text,
            Err(_) if Instant::now() < deadline => thread::sleep(Duration::from_millis(250)),
            Err(error) => {
                if let Some(dialog) = screen::find_titled(phoenix.pid, "Save As") {
                    screen::press_button(dialog, "Cancel");
                }
                return Err(format!("nothing was saved at {}: {error}{}", path.display(), remove_stray(&suggested)));
            }
        }
    };
    if !text.starts_with('[') || !text.trim_end().ends_with(&format!(": {line}")) {
        return Err(format!("the file holds {text:?}, not the line {line:?}"));
    }
    println!("Exported {:?}.", text.trim_end());
    Ok(())
}

/// The pixels of the row `line` is on drawn in a bright colour, as
/// highlighted code is; plain code is a light grey, though a few of its
/// edges are tinted.
fn coloured_text(capture: &screen::Capture, line: &screen::Line) -> usize {
    let mut coloured = 0;
    for y in line.y.max(0)..line.bottom.min(capture.height) {
        for x in 0..capture.width {
            let [r, g, b] = capture.pixel(x, y);
            let (high, low) = (r.max(g).max(b), r.min(g).min(b));
            coloured += usize::from(high > 120 && high - low > 60);
        }
    }
    coloured
}

/// How many pixels on `line`'s band of the capture are within `within` of
/// `rgb` in each channel.
fn pixels_near(capture: &screen::Capture, line: &screen::Line, rgb: [u8; 3], within: u8) -> usize {
    let mut near = 0;
    for y in line.y.max(0)..line.bottom.min(capture.height) {
        for x in 0..capture.width {
            near += usize::from(capture.pixel(x, y).iter().zip(rgb).all(|(&have, want)| have.abs_diff(want) <= within));
        }
    }
    near
}

/// Sends a colour code and checks a swatch of its colour is drawn on its
/// line, and that the line still reads as sent: the marker the host puts
/// before the swatch draws nothing.
fn send_a_colour_code(phoenix: &Phoenix, captures: &Path) -> Result {
    let (line, lines) = send_a_line(phoenix, captures, "colour", "colour check #ff8800")?;
    let window = screen::find_window(phoenix.pid).ok_or("Phoenix's window is gone")?;
    let stamp = line.rsplit(' ').next().unwrap_or_default();
    let (capture, lines) = if lines.iter().any(|shown| shown.text.contains(stamp)) {
        (screen::capture(window)?, lines)
    } else {
        at_present(window, captures, "colour-present")?
    };
    let sent = lines
        .iter()
        .filter(|shown| shown.text.contains(stamp))
        .max_by_key(|shown| shown.y)
        .ok_or("the sent line is not shown; see colour-sent.bmp")?;
    // Between the words and the code is only the swatch, which OCR reads as
    // a character or two at most: a drawn marker would be several boxes.
    let read = squeezed(&sent.text);
    let gap = read
        .find("colourcheck")
        .zip(read.find("ff8800"))
        .and_then(|(words, code)| read.get(words + "colourcheck".len()..code))
        .map(|gap| gap.chars().count());
    if !gap.is_some_and(|gap| gap <= 3) {
        return Err(format!("the line reads \"{}\", not the code as sent; see colour-sent.bmp", sent.text));
    }
    let orange = pixels_near(&capture, sent, [0xff, 0x88, 0x00], 40);
    // The swatch is about 8 by 8; the text around it is grey.
    if orange < 30 {
        return Err(format!("no orange swatch is drawn ({orange} orange pixels); see colour-sent.bmp"));
    }
    println!("The swatch is drawn ({orange} orange pixels) and the line reads \"{}\".", sent.text);
    Ok(())
}

/// Sends a message that is only a link matching the seeded pattern, and
/// checks it is drawn on the seeded pale yellow highlight and still reads
/// as sent.
fn send_a_highlighted_link(phoenix: &Phoenix, captures: &Path) -> Result {
    let window = open_the_test_dm(phoenix, captures, "link")?;
    let stamp = stamp();
    // OCR cannot read the link on its highlight, so the line is found by
    // the plain words before it.
    screen::type_text(window, &format!("link check {stamp} https://example.com/spancheck{stamp}"));
    thread::sleep(Duration::from_secs(1));
    screen::press_enter(window);
    thread::sleep(Duration::from_secs(12));
    let (capture, lines) = at_present(window, captures, "link-sent")?;
    let sent = lines
        .iter()
        .filter(|shown| shown.text.contains(&stamp.to_string()))
        .max_by_key(|shown| shown.y)
        .ok_or("the sent line is not shown; see link-sent.bmp")?;
    if !squeezed(&sent.text).starts_with(&format!("linkcheck{stamp}")) {
        return Err(format!("the line reads \"{}\", not as sent; see link-sent.bmp", sent.text));
    }
    let yellow = pixels_near(&capture, sent, [0xff, 0xe6, 0x80], 30);
    // The highlight is the link's box: a few thousand pixels.
    if yellow < 500 {
        return Err(format!("the link is not highlighted ({yellow} yellow pixels); see link-sent.bmp"));
    }
    // The words before the link are not.
    let words = (sent.x.max(0)..(sent.x + 40).min(capture.width))
        .flat_map(|x| (sent.y.max(0)..sent.bottom.min(capture.height)).map(move |y| (x, y)))
        .filter(|&(x, y)| capture.pixel(x, y).iter().zip([0xff, 0xe6, 0x80]).all(|(&have, want): (&u8, u8)| have.abs_diff(want) <= 30))
        .count();
    if words > 0 {
        return Err(format!("the words before the link are highlighted ({words} yellow pixels); see link-sent.bmp"));
    }
    println!("The link is highlighted ({yellow} yellow pixels) and reads \"{}\".", sent.text);
    Ok(())
}

/// Sends a code block without a language, on one line, and checks it is
/// drawn highlighted.
fn send_untagged_code(phoenix: &Phoenix, captures: &Path) -> Result {
    let (line, lines) =
        send_a_line(phoenix, captures, "code", "```fn main() { let mut total = 1; println!(\"{total}\"); }```")?;
    let window = screen::find_window(phoenix.pid).ok_or("Phoenix's window is gone")?;
    let stamp = line.rsplit(' ').next().unwrap_or_default();
    // The stamp is drawn after the block, on a line of its own; the block
    // is the line above it that reads its code.
    let (capture, lines) = if lines.iter().any(|shown| shown.text.contains(stamp)) {
        (screen::capture(window)?, lines)
    } else {
        at_present(window, captures, "code-present")?
    };
    let code = lines
        .iter()
        .filter(|shown| squeezed(&shown.text).contains("fnmain"))
        .max_by_key(|shown| shown.y)
        .ok_or("the code block is not shown; see code-sent.bmp")?;
    let coloured = coloured_text(&capture, code);
    // Plain, the line has about 50; highlighted, several hundred.
    if coloured < 200 {
        return Err(format!("the code block is drawn plain ({coloured} coloured pixels); see code-sent.bmp"));
    }
    println!("The code block is highlighted ({coloured} coloured pixels).");
    Ok(())
}

/// Removes the file the check's export saved under the dialog's own name,
/// `suggested`, if it went to the user's Downloads, Documents or Desktop
/// instead of the captures within the last minute. Says what it removed.
fn remove_stray(suggested: &str) -> String {
    let Some(home) = std::env::var_os("USERPROFILE").map(std::path::PathBuf::from) else { return String::new() };
    let mut removed = String::new();
    for folder in ["Downloads", "Documents", "Desktop"] {
        let stray = home.join(folder).join(format!("{suggested}.txt"));
        let recent = std::fs::metadata(&stray)
            .and_then(|meta| meta.modified())
            .is_ok_and(|modified| modified.elapsed().is_ok_and(|age| age < Duration::from_secs(60)));
        if recent && std::fs::remove_file(&stray).is_ok() {
            removed = format!("; removed the copy it saved in {folder}");
        }
    }
    removed
}

/// Sends a message that is only a link to an image and checks the link is
/// shown with the image.
fn send_an_image_link(phoenix: &Phoenix, captures: &Path) -> Result {
    let window = open_the_test_dm(phoenix, captures, "image")?;
    let stamp = stamp();
    screen::type_text(window, &format!("https://cdn.discordapp.com/embed/avatars/1.png?imagelink={stamp}"));
    thread::sleep(Duration::from_secs(1));
    screen::press_enter(window);
    thread::sleep(Duration::from_secs(12));
    let (_, lines) = at_present(window, captures, "image-sent")?;
    if !lines.iter().any(|shown| shown.text.contains(&stamp.to_string())) {
        return Err("the image's link is not shown; see image-sent.bmp".into());
    }
    Ok(())
}

/// Where a check opens a menu: a row it finds afresh each time, since
/// lists move, and text only that row's menu reads.
struct MenuOn<'a> {
    window: HWND,
    /// The row's text, in the DM or channel list.
    row: &'a str,
    confirm: Option<&'a str>,
}

impl MenuOn<'_> {
    fn at(&self) -> Result<(i32, i32)> {
        // A row's tooltip repeats its text above it: move away first.
        let width = screen::capture(self.window)?.width;
        screen::hover(self.window, width / 2, 12);
        thread::sleep(Duration::from_secs(1));
        let shown = screen::capture(self.window)?;
        let wanted = squeezed(self.row);
        screen::read_text(&shown)?
            .into_iter()
            // A channel's row is read with its # before it, or a letter
            // for it.
            .filter(|line| {
                let text = squeezed(&line.text);
                line.x < shown.list_end() && line.y < shown.height * 7 / 8 && text.ends_with(&wanted) && text.len() <= wanted.len() + 2
            })
            // Below any tooltip that is left.
            .max_by_key(|line| line.y)
            .map(|line| line.center())
            .ok_or_else(|| format!("no \"{}\" row to open a menu on", self.row))
    }
}

/// Copies with Phoenix's own `native` item on the menu, then with `item`
/// on the same menu, and returns what each copied. Neither is printed:
/// they are IDs.
fn copy_twice_from_a_menu(on: &MenuOn<'_>, captures: &Path, name: &str, native: &str, item: &str) -> Result<(String, String)> {
    let before = crate::clipboard::text();
    click_in_menu(on.window, captures, &format!("{name}-native"), on.at()?, on.confirm, native)?;
    let id = copied(&before)?;
    if id.is_empty() || !id.bytes().all(|byte| byte.is_ascii_digit()) {
        return Err(format!("{native} copied something that is not an ID"));
    }
    click_in_menu(on.window, captures, name, on.at()?, on.confirm, item)?;
    Ok((id.clone(), copied(&Some(id))?))
}

/// Copies with `item` on the user menu of @Protonn's row in the DM list,
/// and checks it copied `expected` of the ID Copy User ID gives.
fn copy_from_the_test_users_menu(phoenix: &Phoenix, captures: &Path, name: &str, item: &str, expected: fn(&str) -> String) -> Result {
    let _saved = crate::clipboard::Saved::take();
    let (window, _) = crate::live::open_conversation(phoenix, captures, name)?;
    let mute = format!("Mute @{}", crate::live::CONVERSATION);
    let on = MenuOn { window, row: crate::live::CONVERSATION, confirm: Some(&mute) };
    let (id, text) = copy_twice_from_a_menu(&on, captures, name, "Copy User ID", item)?;
    if text != expected(&id) {
        return Err(format!("{item} did not copy {} for the user Copy User ID gives", expected("<id>")));
    }
    println!("{item} copied {} for the user Copy User ID gives.", expected("<id>"));
    Ok(())
}

fn copy_a_user_url(phoenix: &Phoenix, captures: &Path) -> Result {
    copy_from_the_test_users_menu(phoenix, captures, "user-url", "Copy User URL", |id| format!("<https://discord.com/users/{id}>"))
}

fn copy_a_user_mention(phoenix: &Phoenix, captures: &Path) -> Result {
    copy_from_the_test_users_menu(phoenix, captures, "user-mention", "Copy User Mention", |id| format!("<@{id}>"))
}

/// The test account's own server the checks of channel and server menus
/// use, and a text channel in it.
const TEST_SERVER: &str = "Probe Atlas";
const TEST_CHANNEL: &str = "alerts";
/// Opens the test server's channel through the quick switcher ("Find or
/// start a conversation"), so the server icons, and any folder they are
/// in, are left as they are. Returns the window and where the server's
/// name heads its list of channels. Nothing but the test server is opened.
fn open_the_test_server(phoenix: &Phoenix, captures: &Path, name: &str) -> Result<(HWND, (i32, i32))> {
    let (window, opened) = crate::live::open_conversation(phoenix, captures, name)?;
    Ok((window, switch_to_the_test_server(window, &opened, captures, name)?))
}

/// Opens the test server's channel from a window that shows the list of
/// direct messages, as `opened` is of it. Returns where the server's name
/// heads its list of channels.
pub(crate) fn switch_to_the_test_server(window: HWND, opened: &screen::Capture, captures: &Path, name: &str) -> Result<(i32, i32)> {
    let server = squeezed(TEST_SERVER);
    let find = screen::read_text(opened)?
        .into_iter()
        .find(|line| line.x < opened.list_end() && squeezed(&line.text).contains("findorstart"))
        .ok_or("no \"Find or start a conversation\" button")?;
    let (x, y) = find.center();
    screen::click(window, x, y);
    thread::sleep(Duration::from_secs(2));
    screen::type_text(window, &format!("#{TEST_CHANNEL}"));
    thread::sleep(Duration::from_secs(3));
    let switcher = screen::capture(window)?;
    switcher.save(&captures.join(format!("{name}-switcher.bmp")));
    let lines = screen::read_text(&switcher)?;
    // A result names the channel left of its server, on the same row: read
    // as "# alerts", with the category after it. The whole window's reading
    // misses the highlighted first result's name at times, so the row is
    // read again, larger, before it is passed over.
    let on_the_row = |beside: &screen::Line, lines: &[screen::Line]| {
        lines
            .iter()
            .find(|line| {
                let text = squeezed(&line.text);
                (line.center().1 - beside.center().1).abs() < 12
                    && text.trim_start_matches(|character: char| !character.is_alphanumeric()).starts_with(TEST_CHANNEL)
            })
            .cloned()
    };
    let mut result = None;
    for beside in lines.iter().filter(|line| squeezed(&line.text).contains(&server)) {
        result = on_the_row(beside, &lines);
        if result.is_none() {
            let row = (0, beside.y - 28, beside.x, beside.bottom + 28);
            result = on_the_row(beside, &read_enlarged(&switcher, row)?);
        }
        if result.is_some() {
            break;
        }
    }
    let Some(result) = result else {
        // Whatever was typed goes, wherever it went.
        screen::press_backspace(window, 20);
        screen::press_escape(window);
        return Err(format!("the quick switcher shows no #{TEST_CHANNEL} in {TEST_SERVER}; see {name}-switcher.bmp"));
    };
    let (x, y) = result.center();
    screen::click(window, x, y);
    thread::sleep(Duration::from_secs(4));
    let shown = screen::capture(window)?;
    shown.save(&captures.join(format!("{name}-server.bmp")));
    let header = screen::read_text(&shown)?
        .into_iter()
        .find(|line| line.x < shown.list_end() && line.y < shown.height / 6 && squeezed(&line.text).contains(&server))
        .ok_or_else(|| format!("\"{TEST_SERVER}\" did not open; see {name}-server.bmp"))?;
    Ok(header.center())
}

fn copy_a_channel_mention(phoenix: &Phoenix, captures: &Path) -> Result {
    let _saved = crate::clipboard::Saved::take();
    let (window, _) = open_the_test_server(phoenix, captures, "channel-mention")?;
    let on = MenuOn { window, row: TEST_CHANNEL, confirm: Some("Copy Channel ID") };
    let (id, text) = copy_twice_from_a_menu(&on, captures, "channel-mention", "Copy Channel ID", "Copy Channel Mention")?;
    if text != format!("<#{id}>") {
        return Err("Copy Channel Mention did not copy <#id> for the channel Copy Channel ID gives".into());
    }
    println!("Copy Channel Mention copied <#id> for the channel Copy Channel ID gives.");
    Ok(())
}

/// Whether text read off the screen holds a message's time: one alone at
/// its end, as today's have ("13:56"), "Today at", "Yesterday at" or a date.
fn holds_time(text: &str) -> bool {
    let text = text.to_lowercase();
    let alone = |word: &str| {
        word.split_once(':').is_some_and(|(hour, minute)| {
            (1..=2).contains(&hour.len()) && minute.len() == 2 && [hour, minute].iter().all(|part| part.bytes().all(|b| b.is_ascii_digit()))
        })
    };
    if text.split_whitespace().next_back().is_some_and(alone) {
        return true;
    }
    text.contains("today at")
        || text.contains("yesterday at")
        // A date, read with its time as one word at times: "21/08/202617:28".
        || text.split_whitespace().any(|word| {
            let parts: Vec<&str> = word.split('/').collect();
            parts.len() == 3 && parts.iter().all(|part| part.starts_with(|c: char| c.is_ascii_digit()))
        })
}

/// The author lines' names in a server channel's chat, as read, top to
/// bottom, at most one per name, and where each one's picture is: a click
/// on it opens their profile, whatever of the name was read (a server's tag
/// beside it, at times). The OCR reads a name and its time as one piece or
/// as two.
fn author_names(capture: &screen::Capture, lines: &[screen::Line]) -> Vec<(String, (i32, i32))> {
    let mut names: Vec<(String, (i32, i32))> = Vec::new();
    let mut times: Vec<&screen::Line> =
        lines.iter().filter(|line| line.x > capture.list_end() && line.x < capture.width * 3 / 4 && holds_time(&line.text)).collect();
    times.sort_by_key(|line| line.y);
    for time in times {
        let words: Vec<&str> = time.text.split_whitespace().collect();
        let at = words
            .iter()
            .position(|word| word.eq_ignore_ascii_case("today") || word.eq_ignore_ascii_case("yesterday") || word.starts_with(|c: char| c.is_ascii_digit()))
            .unwrap_or(0);
        let (_, y) = time.center();
        let name = if at > 0 {
            words[..at].join(" ")
        } else {
            // The name is the piece just left of the time, on its row; tags
            // and emoji drawn between them are not read.
            let Some(left) = lines.iter().filter(|line| line.right <= time.x + 4 && time.x - line.right < 160 && (line.y - time.y).abs() < 10).max_by_key(|line| line.right)
            else {
                continue;
            };
            left.text.clone()
        };
        if !name.is_empty() && !names.iter().any(|(known, _)| *known == name) {
            names.push((name, (capture.list_end() + 36, y + 9)));
        }
    }
    names
}

/// The first role in an open profile, as `(centre, left edge, text)`. The
/// small "Roles" heading reads unreliably, so the roles are found from the
/// profile's message box ("Message @name") right below them: the top row of
/// names just above it with a role's dot drawn left of them.
fn first_role(capture: &screen::Capture, lines: &[screen::Line]) -> Option<((i32, i32), i32, String)> {
    let message_box = lines
        .iter()
        .filter(|line| line.x > capture.list_end() && squeezed(&line.text).starts_with("message@"))
        .max_by_key(|line| line.y)?;
    let dot = |line: &screen::Line| {
        let (_, y) = line.center();
        // The profile's background, left of the role's pill.
        let back = capture.pixel((line.x - 44).max(0), y);
        let differs = |pixel: [u8; 3]| pixel.iter().zip(back).map(|(&a, b)| u32::from(a.abs_diff(b))).sum::<u32>() > 120;
        pixels_where(capture, (line.x - 26, y - 6, line.x - 2, y + 7), differs) >= 10
    };
    let pills: Vec<&screen::Line> = lines
        .iter()
        .filter(|line| {
            line.y < message_box.y - 10 && line.y > message_box.y - 130 && line.x > message_box.x - 40 && line.x < message_box.x + 320
        })
        .filter(|line| dot(line))
        .collect();
    // The roles are the rows right above the message box; a line further
    // up (View Full Bio, a game collection) is not one.
    let mut rows: Vec<i32> = pills.iter().map(|line| line.y).collect();
    rows.sort_unstable_by(|a, b| b.cmp(a));
    let mut top = *rows.first()?;
    for &row in &rows[1..] {
        if top - row > 40 {
            break;
        }
        top = row;
    }
    let pill = pills.iter().filter(|line| (line.y - top).abs() < 8).min_by_key(|line| line.x)?;
    // Near the name's start: OCR reads two pills in a row as one line.
    let (_, y) = pill.center();
    Some(((pill.x + 16, y), pill.x, pill.text.clone()))
}

/// Opens server channels (read only, see `crate::live::open_server_channel`)
/// until one has an author with a role: their profile, opened from their
/// picture, shows one. Returns the window, where the picture is and the role as
/// `first_role` gives it, with the profile left open. Nothing but names is
/// clicked, and Escape closes each profile that shows no role.
fn open_a_role(phoenix: &Phoenix, captures: &Path, name: &str) -> Result<(HWND, (i32, i32), ((i32, i32), i32, String))> {
    open_an_authors_role(phoenix, captures, name, |_, _| true).map(|(window, at, role, _)| (window, at, role))
}

/// A role read in a profile: where its name is, where the name starts, and
/// the name.
type ShownRole = ((i32, i32), i32, String);

/// As `open_a_role`, with the author's name as read, taking the first role
/// `wanted` holds for (given the profile's capture).
fn open_an_authors_role(
    phoenix: &Phoenix,
    captures: &Path,
    name: &str,
    wanted: impl Fn(&screen::Capture, &ShownRole) -> bool,
) -> Result<(HWND, (i32, i32), ShownRole, String)> {
    let mut found = None;
    crate::live::visit_server_channels(phoenix, captures, name, ROLE_SERVERS, |window, _| {
        found = an_authors_role(window, captures, name, &wanted)?;
        Ok(found.is_some())
    })?;
    found.ok_or_else(|| format!("no author's profile showed a role; see {name}-chat.bmp"))
}

/// The most servers opened to find an author with a role.
const ROLE_SERVERS: usize = 6;

/// The first author in the channel shown whose profile has a role `wanted`
/// holds for, as `open_an_authors_role` returns them.
fn an_authors_role(
    window: HWND,
    captures: &Path,
    name: &str,
    wanted: &impl Fn(&screen::Capture, &ShownRole) -> bool,
) -> Result<Option<(HWND, (i32, i32), ShownRole, String)>> {
    thread::sleep(Duration::from_secs(5));
    let chat = screen::capture(window)?;
    chat.save(&captures.join(format!("{name}-chat.bmp")));
    let read = screen::read_text(&chat)?;
    let timed: Vec<&str> = read.iter().filter(|line| holds_time(&line.text)).map(|line| line.text.as_str()).collect();
    println!("{name}: lines with a time: {timed:?}");
    let authors = author_names(&chat, &read);
    for (index, (author, at)) in authors.iter().take(5).enumerate() {
        let Some((role, profile)) = role_in_profile(window, captures, &format!("{name}-profile-{index}"), *at)? else {
            println!("{name}: {author}'s profile shows no role");
            continue;
        };
        println!("{name}: {author}'s profile shows the role \"{}\"", role.2);
        if !wanted(&profile, &role) {
            println!("{name}: the role is not one this check takes");
            screen::press_escape(window);
            thread::sleep(Duration::from_secs(1));
            continue;
        }
        return Ok(Some((window, *at, role, author.clone())));
    }
    Ok(None)
}

/// What the profile opened from the picture `x` across reads: it opens right
/// of the picture, 300 pixels wide. It is read by itself: OCR of the whole
/// window reads the chat beside it into it, and can leave out one drawn over
/// a picture of its own.
fn read_profile(shown: &screen::Capture, x: i32) -> Result<Vec<screen::Line>> {
    screen::read_text_in(shown, (x + 24, 0, x + 332, shown.height), 2)
}

/// Opens the profile of the picture at `at` and returns its first role and
/// the capture, or closes it again and returns `None` when it shows none.
fn role_in_profile(window: HWND, captures: &Path, name: &str, (x, y): (i32, i32)) -> Result<Option<(ShownRole, screen::Capture)>> {
    screen::click(window, x, y);
    // A profile's effect plays over it for its first seconds.
    thread::sleep(Duration::from_secs(8));
    let profile = screen::capture(window)?;
    profile.save(&captures.join(format!("{name}.bmp")));
    let lines = read_profile(&profile, x)?;
    let role = first_role(&profile, &lines);
    if role.is_none() {
        let near: Vec<(&str, i32, i32)> = lines
            .iter()
            .filter(|line| line.text.to_lowercase().contains("role") || line.y > profile.height * 3 / 4)
            .map(|line| (line.text.as_str(), line.x, line.y))
            .collect();
        println!("{name}: no role read; the lines near the profile's end read {near:?}");
        screen::press_escape(window);
        thread::sleep(Duration::from_secs(1));
    }
    Ok(role.map(|role| (role, profile)))
}

/// The role menu's own item, which only it has.
const ROLE_MENU: &str = "Copy Role ID";

/// CopyRoleMention: in a server channel, an author's first role copies
/// `<@&id>` for the role Phoenix's own Copy Role ID gives.
fn copy_a_role_mention(phoenix: &Phoenix, captures: &Path) -> Result {
    let _saved = crate::clipboard::Saved::take();
    let (window, author, (pill, _, _)) = open_a_role(phoenix, captures, "role-mention")?;
    let before = crate::clipboard::text();
    click_in_menu(window, captures, "role-mention-native", pill, Some("Copy Role Mention"), ROLE_MENU)?;
    let id = copied(&before)?;
    if id.is_empty() || !id.bytes().all(|byte| byte.is_ascii_digit()) {
        return Err("Copy Role ID copied something that is not an ID".into());
    }
    // The same role again; the profile is opened again, if the click closed it.
    let after = screen::capture(window)?;
    let pill = match first_role(&after, &read_profile(&after, author.0)?) {
        Some(_) => pill,
        None => role_in_profile(window, captures, "role-mention-again", author)?.ok_or("the profile shows no role the second time")?.0.0,
    };
    click_in_menu(window, captures, "role-mention", pill, Some(ROLE_MENU), "Copy Role Mention")?;
    let mention = copied(&Some(id.clone()))?;
    screen::press_escape(window);
    if mention != format!("<@&{id}>") {
        return Err(format!("Copy Role Mention copied {mention:?}, not <@&id> of the role {id} Copy Role ID gives"));
    }
    println!("Copy Role Mention copied <@&id> for the role Copy Role ID gives.");
    Ok(())
}

/// InRole: in a server channel, View Members in Role on an author's first
/// role opens a window that counts the members Phoenix knows of with it.
fn list_a_roles_members(phoenix: &Phoenix, captures: &Path) -> Result {
    const TITLE: &str = "Members in ";
    let (window, _, (pill, _, role), author) = open_an_authors_role(phoenix, captures, "in-role", |_, _| true)?;
    click_in_menu(window, captures, "in-role", pill, Some(ROLE_MENU), "View Members in Role")?;
    let (dialog, shown) = plugin_window(phoenix, captures, TITLE, "in-role-dialog")?;
    let read = match text_of_plugin_window(phoenix, dialog) {
        Some(text) if !text.is_empty() => text,
        _ => shown.iter().map(|shown| shown.text.as_str()).collect::<Vec<_>>().join("\n"),
    };
    press(phoenix, dialog, TITLE, "Close")?;
    screen::press_escape(window);
    let count = read.split_whitespace().next().and_then(|count| count.parse::<usize>().ok());
    let listed = squeezed(&read).contains(&squeezed(&author));
    println!("InRole: the window for \"{role}\" counts {count:?} members; {author} is {}listed.", if listed { "" } else { "not " });
    match count {
        Some(count) if count > 0 => Ok(()),
        _ => Err(format!("the window lists no one with \"{role}\", which {author} has; it reads {read:?}")),
    }
}

/// BetterRoleContext: in a server channel, Copy Role Color on an author's
/// first role copies `#rrggbb`, and the dot drawn left of the role's name
/// is that colour. A role without a colour copies nothing, so the profiles
/// are tried until one's first role has a colour.
fn copy_a_role_colour(phoenix: &Phoenix, captures: &Path) -> Result {
    let _saved = crate::clipboard::Saved::take();
    // A role without a colour has a grey or white dot; a profile's own
    // colours behind it are darker than a dot.
    let coloured = |profile: &screen::Capture, &((_, y), left, _): &ShownRole| {
        let saturated = |pixel: [u8; 3]| {
            let (high, low) = (*pixel.iter().max().unwrap_or(&0), *pixel.iter().min().unwrap_or(&0));
            high >= 120 && high - low > 24
        };
        pixels_where(profile, (left - 28, y - 8, left, y + 8), saturated) >= 6
    };
    let (window, _, (pill, left, role), _) = open_an_authors_role(phoenix, captures, "role-colour", coloured)?;
    let before = crate::clipboard::text();
    click_in_menu(window, captures, "role-colour", pill, Some(ROLE_MENU), "Copy Role Color")?;
    let colour = copied(&before).map_err(|_| format!("Copy Role Color copied nothing for \"{role}\"; it may have no colour"))?;
    let profile = screen::capture(window)?;
    screen::press_escape(window);
    let parsed = colour
        .strip_prefix('#')
        .filter(|hex| hex.len() == 6)
        .and_then(|hex| u32::from_str_radix(hex, 16).ok())
        .ok_or_else(|| format!("Copy Role Color copied {colour:?}, not #rrggbb"))?;
    let wanted = [(parsed >> 16) as u8, (parsed >> 8) as u8, parsed as u8];
    let (_, y) = pill;
    let near = |pixel: [u8; 3]| pixel.iter().zip(wanted).all(|(&a, b)| a.abs_diff(b) < 24);
    let dot = pixels_where(&profile, (left - 28, y - 8, left, y + 8), near);
    println!("Copy Role Color copied {colour} for \"{role}\"; {dot} pixels of that colour are left of its name.");
    if dot < 6 {
        return Err(format!("the role's dot is not {colour}; see role-colour-clicked.bmp"));
    }
    Ok(())
}

/// Copies the test server's ID with the fixture's item on its menu, and
/// checks it is the ID Phoenix's own Copy Server ID gives.
fn copy_from_the_server_menu(phoenix: &Phoenix, captures: &Path) -> Result {
    // Only the server menu reads this.
    const CONFIRM: Option<&str> = Some("Hide Muted Channels");
    let _saved = crate::clipboard::Saved::take();
    // A right-click on the server's name above its channels opens the
    // same menu as on its icon, which may be shut away in a folder.
    let (window, icon) = open_the_test_server(phoenix, captures, "server-menu")?;
    let before = crate::clipboard::text();
    // Phoenix's own item is in a submenu.
    click_in_menu(window, captures, "server-menu-native", icon, CONFIRM, "Copy Server Info")?;
    let submenu = screen::capture(window)?;
    click_item(window, captures, "server-menu-submenu", &screen::read_text(&submenu)?, "Copy Server ID")?;
    let id = copied(&before)?;
    if id.is_empty() || !id.bytes().all(|byte| byte.is_ascii_digit()) {
        return Err("Copy Server ID copied something that is not an ID".into());
    }
    click_in_menu(window, captures, "server-menu", icon, CONFIRM, "Server Menu Check")?;
    if copied(&Some(id.clone()))? != format!("server {id}") {
        return Err("the server menu's item was told of a server other than the one Copy Server ID gives".into());
    }
    println!("The server menu's item was told the ID Copy Server ID gives.");
    Ok(())
}

/// The test server's ID, from Phoenix's own Copy Server ID in the menu on
/// its name above its channels (`at`). It is not printed.
fn copy_the_test_servers_id(window: HWND, captures: &Path, name: &str, at: (i32, i32)) -> Result<String> {
    let before = crate::clipboard::text();
    click_in_menu(window, captures, &format!("{name}-native"), at, Some("Hide Muted Channels"), "Copy Server Info")?;
    let submenu = screen::capture(window)?;
    click_item(window, captures, &format!("{name}-submenu"), &screen::read_text(&submenu)?, "Copy Server ID")?;
    let id = copied(&before)?;
    if id.is_empty() || !id.bytes().all(|byte| byte.is_ascii_digit()) {
        return Err("Copy Server ID copied something that is not an ID".into());
    }
    Ok(id)
}

/// ServerInfo: Server Info on the test server's menu shows a window with
/// its name, creation date, owner and roles, and its Copy button copies the
/// ID Phoenix's own Copy Server ID gives.
fn show_a_servers_info(phoenix: &Phoenix, captures: &Path) -> Result {
    const TITLE: &str = "Server info";
    let _saved = crate::clipboard::Saved::take();
    let (window, header) = open_the_test_server(phoenix, captures, "server-info")?;
    let id = copy_the_test_servers_id(window, captures, "server-info", header)?;
    click_in_menu(window, captures, "server-info", header, Some("Hide Muted Channels"), "View Server Info")?;
    let (dialog, lines) = plugin_window(phoenix, captures, TITLE, "server-info-window")?;
    let read: String = lines.iter().map(|shown| squeezed(&shown.text)).collect();
    for wanted in [TEST_SERVER, "Created:", "Owner", "Roles:", "Members"] {
        if !read.contains(&squeezed(wanted)) {
            return Err(format!("the window does not show \"{wanted}\"; see server-info-window.bmp"));
        }
    }
    press(phoenix, dialog, TITLE, "Copy")?;
    let text = copied(&Some(id.clone()))?;
    if !text.starts_with(TEST_SERVER) || !text.lines().any(|line| line == format!("ID: {id}")) {
        return Err("Copy did not copy the server's name and the ID Copy Server ID gives".into());
    }
    let shown: Vec<&str> = text.lines().filter(|line| !line.starts_with("ID:")).collect();
    println!("ServerInfo showed and copied the server Copy Server ID names: {shown:?}.");
    Ok(())
}

/// The test server's other text channel, which has the account's join
/// message; the test channel's authors are an app's webhook, no member.
const JOIN_CHANNEL: &str = "landing";
/// The account's join message there reads "<name> just landed."; the name
/// is in a display font the OCR reads only at times.
const JOINED: &str = "justlanded";

/// PermissionsViewer: View Server Permissions on the test server's menu
/// lists its roles and @everyone; View Permissions on the account's own
/// menu, opened from its name on its join message in #landing (opened to
/// read), says what it may do there.
fn view_permissions(phoenix: &Phoenix, captures: &Path) -> Result {
    let (window, header) = open_the_test_server(phoenix, captures, "permissions")?;
    click_in_menu(window, captures, "permissions-server", header, Some("Hide Muted Channels"), "View Server Permissions")?;
    let (dialog, lines) = plugin_window(phoenix, captures, "Server permissions", "permissions-server-window")?;
    let read: Vec<&str> = lines.iter().map(|line| line.text.as_str()).collect();
    if !read.iter().any(|line| squeezed(line).contains("@everyone")) {
        return Err(format!("the window does not show @everyone (it reads {read:?}); see permissions-server-window.bmp"));
    }
    shut(phoenix, dialog, "Server permissions")?;
    let list = screen::capture(window)?;
    let channel = screen::read_text(&list)?
        .into_iter()
        .find(|line| line.x < list.list_end() && line.text.contains('#') && squeezed(&line.text).ends_with(JOIN_CHANNEL))
        .ok_or("no #landing in the channel list")?;
    let (x, y) = channel.center();
    screen::click(window, x, y);
    thread::sleep(Duration::from_secs(4));
    let capture = screen::capture(window)?;
    capture.save(&captures.join("permissions-landing.bmp"));
    let lines = screen::read_text(&capture)?;
    let member = lines.iter().find(|line| line.x > capture.list_end() && squeezed(&line.text).contains(JOINED)).ok_or_else(|| {
        let read: Vec<&str> = lines.iter().map(|line| line.text.as_str()).collect();
        format!("no join message of the account in #{JOIN_CHANNEL} (it reads {read:?})")
    })?;
    // The name starts the text, or where it was not read is just left of it.
    let name = member.x + if squeezed(&member.text).starts_with(JOINED) { -25 } else { 25 };
    click_in_menu(window, captures, "permissions-user", (name, member.center().1), None, "View Permissions")?;
    let (dialog, lines) = plugin_window(phoenix, captures, "Permissions", "permissions-user-window")?;
    let read: Vec<String> = lines.iter().map(|shown| shown.text.clone()).collect();
    let squeezed_read: String = read.iter().map(|text| squeezed(text)).collect();
    shut(phoenix, dialog, "Permissions")?;
    if !squeezed_read.contains(&squeezed(&format!("In {TEST_SERVER}"))) || !squeezed_read.contains("roles:") {
        return Err(format!("the member's window does not say their roles in {TEST_SERVER}; it reads {read:?}"));
    }
    println!("PermissionsViewer: the server's roles, and for the account, from {:?}: {read:?}.", member.text);
    Ok(())
}

/// ImplicitRelationships: its page lists who is not a friend under its
/// heading.
fn list_who_is_not_a_friend(phoenix: &Phoenix, captures: &Path) -> Result {
    let (window, _) = crate::live::open_conversation(phoenix, captures, "implicit")?;
    let heading = |text: &str| squeezed(text) == "notyourfriends";
    let lines = crate::e2e::plugin_page(phoenix, window, captures, "ImplicitRelationships", heading, "implicit-page")?;
    screen::press_escape(window);
    let at = lines.iter().position(|line| heading(&line.text)).ok_or("the page has no \"Not your friends\" heading")?;
    // The heading and how many; the names below are the account's DMs and
    // are not printed.
    let read: Vec<&str> = lines[at..].iter().take(2).map(|line| line.text.as_str()).collect();
    println!("ImplicitRelationships' page reads {read:?}.");
    Ok(())
}

/// MutualGroupDMs: @Protonn's full profile shows the group DMs the test
/// account shares with them, under the bio.
fn show_mutual_groups(phoenix: &Phoenix, captures: &Path) -> Result {
    let window = open_the_test_dm(phoenix, captures, "mutual-groups")?;
    let (capture, _) = show_the_profile(window, captures, "mutual-groups-profile")?;
    let lines = screen::read_text(&capture)?;
    // The line is small, and the OCR sometimes drops a word of it. Only
    // what comes before the group names is printed.
    let counted = |text: &str| text.split(':').next().unwrap_or_default().trim().to_owned();
    let line = lines
        .iter()
        .find(|line| {
            let text = squeezed(&line.text);
            text.contains("mutual") && (text.contains("group") || text.contains("dm"))
        })
        .ok_or_else(|| {
            let read: Vec<String> =
                lines.iter().filter(|line| line.text.to_lowercase().contains("mutual")).map(|line| counted(&line.text)).collect();
            format!("the profile shows no mutual group DMs (it reads {read:?}); see mutual-groups-profile.bmp")
        })?;
    println!("@{}'s profile reads {:?}.", crate::live::CONVERSATION, counted(&line.text));
    Ok(())
}

/// Sends a link in the @Protonn DM, copies it with Phoenix's own Copy Link
/// and then with the fixture's item on the same menu, and checks the item
/// was told the same link.
fn copy_from_a_links_menu(phoenix: &Phoenix, captures: &Path) -> Result {
    // Only a link's menu has Copy Link (a message's has Copy Message Link).
    const CONFIRM: Option<&str> = Some("Open Link");
    let _saved = crate::clipboard::Saved::take();
    let (line, lines) = send_a_line(phoenix, captures, "link", "https://example.com/linkcheck")?;
    let window = screen::find_window(phoenix.pid).ok_or("Phoenix's window is gone")?;
    let stamp = line.rsplit(' ').next().unwrap_or_default();
    let sent = lines
        .iter()
        .filter(|shown| shown.text.contains(stamp) && shown.text.contains("example.com"))
        .max_by_key(|shown| shown.y)
        .ok_or_else(|| format!("\"{line}\" is not shown as sent"))?;
    // On the link, at the start of the line.
    let at = (sent.x + 40, (sent.y + sent.bottom) / 2);
    let before = crate::clipboard::text();
    click_in_menu(window, captures, "link-native", at, CONFIRM, "Copy Link")?;
    let link = copied(&before)?;
    if !link.starts_with("https://example.com/linkcheck") {
        return Err("Copy Link did not copy the link that was sent".into());
    }
    click_in_menu(window, captures, "link", at, CONFIRM, "Link Menu Check")?;
    if copied(&Some(link.clone()))? != format!("link {link}") {
        return Err("the link's item was told of a link other than the one Copy Link gives".into());
    }
    println!("The link's item was told the link Copy Link gives.");
    Ok(())
}

/// Sends an image's link with text in the @Protonn DM, so Phoenix shows
/// the image below the line, and clicks Search Image on the image's menu.
/// The open probe reports the search Phoenix's shell would have opened.
fn search_for_an_image(phoenix: &Phoenix, captures: &Path) -> Result {
    // Only an image's menu has Copy Image.
    const CONFIRM: Option<&str> = Some("Copy Image");
    let (line, lines) =
        send_a_line(phoenix, captures, "image-search", "image search check https://cdn.discordapp.com/embed/avatars/2.png")?;
    let window = screen::find_window(phoenix.pid).ok_or("Phoenix's window is gone")?;
    let stamp = line.rsplit(' ').next().unwrap_or_default();
    let sent = lines
        .iter()
        .filter(|shown| shown.text.contains(stamp))
        .max_by_key(|shown| shown.y)
        .ok_or_else(|| format!("\"{line}\" is not shown as sent"))?;
    // The image is shown below the line, as wide as it is tall.
    let at = (sent.x + 60, sent.bottom + 70);
    click_in_menu(window, captures, "image-search", at, CONFIRM, "Search Image")
}

/// Sends `file`, made in the captures, with a stamped line in the @Protonn
/// DM: Upload a File from the message box's + opens Windows' Open dialog,
/// where its path is typed. Returns the line and what the window shows
/// once it is sent.
pub(crate) fn send_a_file(phoenix: &Phoenix, captures: &Path, name: &str, file: &str, contents: &[u8], text: &str) -> Result<(String, Vec<screen::Line>)> {
    let path = captures.join(file);
    std::fs::write(&path, contents).map_err(|error| format!("cannot write {}: {error}", path.display()))?;
    let window = open_the_test_dm(phoenix, captures, name)?;
    // The + is left of the placeholder, in the message box.
    let capture = screen::capture(window)?;
    let placeholder = format!("message@{}", crate::live::CONVERSATION.to_lowercase());
    let shown = screen::read_text(&capture)?;
    let message_box = shown
        .iter()
        .find(|line| squeezed(&line.text).contains(&placeholder))
        .ok_or("the message box's placeholder is not shown")?;
    let (_, y) = message_box.center();
    screen::click(window, message_box.x - 36, y);
    thread::sleep(Duration::from_secs(2));
    let menu = screen::capture(window)?;
    menu.save(&captures.join(format!("{name}-plus.bmp")));
    let shown = screen::read_text(&menu)?;
    click_item(window, captures, &format!("{name}-plus"), &shown, "Upload a File")?;
    // Windows' Open dialog can take a while on a busy machine.
    let deadline = Instant::now() + Duration::from_secs(20);
    let dialog = loop {
        if let Some(dialog) = screen::find_titled(phoenix.pid, "Open") {
            break dialog;
        }
        if Instant::now() > deadline {
            return Err(format!("no Open dialog came after Upload a File; see {name}-plus-clicked.bmp"));
        }
        thread::sleep(Duration::from_millis(250));
    };
    thread::sleep(Duration::from_secs(1));
    screen::capture(dialog)?.save(&captures.join(format!("{name}-open.bmp")));
    let Some(name_box) = screen::file_name_box(dialog) else {
        screen::press_button(dialog, "Cancel");
        return Err(format!("the Open dialog has no file name box; see {name}-open.bmp"));
    };
    let typed = path.display().to_string();
    screen::clear_text(name_box);
    screen::type_text(name_box, &typed);
    thread::sleep(Duration::from_secs(1));
    if screen::text_of(name_box) != typed {
        screen::press_button(dialog, "Cancel");
        return Err("the file's path did not take in the Open dialog; cancelled".into());
    }
    screen::press_enter(name_box);
    thread::sleep(Duration::from_secs(3));
    if let Some(dialog) = screen::find_titled(phoenix.pid, "Open") {
        screen::press_button(dialog, "Cancel");
        return Err("the Open dialog stayed open; cancelled".into());
    }
    // The small type of the name can read wrong once; it is read again.
    for attempt in 0.. {
        let attached = screen::capture(window)?;
        attached.save(&captures.join(format!("{name}-attached.bmp")));
        let mut read = screen::read_text(&attached)?;
        // Enlarged too, from the foot of the window, where it is.
        let foot = (0, attached.height * 2 / 3, attached.width, attached.height);
        read.extend(screen::read_text_in(&attached, foot, 2)?);
        if read.iter().any(|line| shows_file(&line.text, file)) {
            break;
        }
        if attempt == 2 {
            // Only the message box's lines, not the conversation list's.
            let read: Vec<&str> =
                read.iter().filter(|line| line.y > attached.height * 2 / 3).map(|line| line.text.as_str()).collect();
            return Err(format!("{file} is not shown in the message box, which reads {read:?}; see {name}-attached.bmp"));
        }
        thread::sleep(Duration::from_secs(1));
    }
    send_another(window, captures, name, text)
}

/// Forwards the lowest shown line holding `stamp` to the @Protonn DM
/// itself, from its menu and Phoenix's forward dialog. The Phoenix it runs
/// in must end itself on a message for any other conversation
/// (`PROTONCORD_PROBE_CHANNEL`): the dialog lists them all.
pub(crate) fn forward_a_shown_line(phoenix: &Phoenix, captures: &Path, name: &str, stamp: &str) -> Result {
    let window = screen::find_window(phoenix.pid).ok_or("Phoenix's window is gone")?;
    pick_on_a_shown_line(window, captures, name, stamp, "Forward")?;
    thread::sleep(Duration::from_secs(2));
    // Only the dialog's own words and the test conversation's name are
    // ever printed: it lists the account's other conversations.
    let conversation = crate::live::CONVERSATION.to_lowercase();
    let own = |line: &&screen::Line| {
        let text = squeezed(&line.text);
        ["forward", "send", "search", "optional", "select", "share", conversation.as_str()]
            .iter()
            .any(|word| text.contains(word))
    };
    let read = |lines: &[screen::Line]| -> Vec<String> {
        lines.iter().filter(own).map(|line| format!("{:?}@{},{}", line.text, line.x, line.y)).collect()
    };
    // The dialog, from its title to its Send button: the title, the button
    // and, between them and in the title's column, the conversation's row,
    // which is below `under` (the search field holding the typed name).
    type Dialog = (screen::Line, Option<screen::Line>, Option<screen::Line>);
    let dialog = |lines: &[screen::Line], under: Option<i32>| -> Option<Dialog> {
        let title = lines.iter().find(|line| squeezed(&line.text) == "forwardto")?.clone();
        let send = lines.iter().filter(|line| line.y > title.y && squeezed(&line.text) == "send").max_by_key(|line| line.y);
        let row = lines
            .iter()
            .filter(|line| crate::live::names_the_conversation(&line.text))
            .filter(|line| line.y > under.unwrap_or(title.y) && send.is_none_or(|send| line.y < send.y))
            .filter(|line| line.x > title.x - 20 && line.x < title.x + 200)
            .min_by_key(|line| line.y);
        Some((title, send.cloned(), row.cloned()))
    };
    let opened = screen::capture(window)?;
    opened.save(&captures.join(format!("{name}-dialog.bmp")));
    let mut listed = screen::read_text(&opened)?;
    let Some((title, mut send, mut row)) = dialog(&listed, None) else {
        screen::press_escape(window);
        return Err(format!("the forward dialog did not open; the window reads {:?}", read(&listed)));
    };
    if row.is_none() {
        // Not among the recent conversations it lists: found by name, in
        // the dialog's own search field and not the conversation's.
        // The field's icon can read as a letter before its word.
        let field = listed
            .iter()
            .find(|line| {
                let near = line.y > title.y && line.x > title.x - 20 && line.x < title.x + 200;
                near && squeezed(&line.text).ends_with("search") && line.text.len() < 10
            })
            .ok_or("the forward dialog has no search field")?;
        let (x, y) = field.center();
        let under = field.y + 20;
        screen::click(window, x, y);
        thread::sleep(Duration::from_secs(1));
        screen::type_text(window, crate::live::CONVERSATION);
        thread::sleep(Duration::from_secs(4));
        let found = screen::capture(window)?;
        found.save(&captures.join(format!("{name}-found.bmp")));
        listed = screen::read_text(&found)?;
        if let Some((_, found_send, found_row)) = dialog(&listed, Some(under)) {
            (send, row) = (found_send, found_row);
        }
    }
    let (Some(row), Some(send)) = (row, send) else {
        screen::press_escape(window);
        return Err(format!("the forward dialog does not list the test conversation; it reads {:?}", read(&listed)));
    };
    let (x, y) = row.center();
    screen::click(window, x, y);
    thread::sleep(Duration::from_secs(2));
    screen::capture(window)?.save(&captures.join(format!("{name}-picked.bmp")));
    let (x, y) = send.center();
    screen::click(window, x, y);
    thread::sleep(Duration::from_secs(8));
    let after = screen::capture(window)?;
    after.save(&captures.join(format!("{name}-forwarded.bmp")));
    // A dialog left open would take what is typed next.
    if dialog(&screen::read_text(&after)?, None).is_some() {
        screen::press_escape(window);
        thread::sleep(Duration::from_secs(1));
        return Err(format!("the forward dialog stayed open after Send; see {name}-forwarded.bmp"));
    }
    Ok(())
}

/// Sends a line, whose menu must not have the items, then a text file
/// with a line. Copies the file message's attachment links and Markdown
/// links from its menu and checks they name the file.
fn copy_attachment_links(phoenix: &Phoenix, captures: &Path) -> Result {
    let _saved = crate::clipboard::Saved::take();
    let (plain, lines) = send_a_line(phoenix, captures, "links-plain", "attachment links plain check")?;
    let window = screen::find_window(phoenix.pid).ok_or("Phoenix's window is gone")?;
    let stamp = plain.rsplit(' ').next().unwrap_or_default();
    let sent = lines.iter().filter(|shown| shown.text.contains(stamp)).max_by_key(|shown| shown.y).ok_or("the plain line is not shown")?;
    menu_lacks(window, captures, "links-plain", sent.center(), "Copy Attachment Links")?;
    let stamp = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |time| time.as_secs());
    let file = format!("links-{stamp}.txt");
    let (line, lines) = send_a_file(phoenix, captures, "links", &file, b"attachment links check\n", "attachment links check")?;
    let window = screen::find_window(phoenix.pid).ok_or("Phoenix's window is gone")?;
    let at = file_under(&lines, &line, &file)?;
    let before = crate::clipboard::text();
    click_in_menu(window, captures, "links", at, None, "Copy Attachment Links")?;
    let links = copied(&before)?;
    if !links.starts_with("https://cdn.discordapp.com/attachments/") || !links.contains(&file) || links.contains('\n') {
        return Err(format!("Copy Attachment Links copied {links:?}, not the one file's link"));
    }
    click_in_menu(window, captures, "links-markdown", at, None, "Copy as Markdown Links")?;
    let markdown = copied(&Some(links.clone()))?;
    if markdown != format!("[{file}]({links})") {
        return Err(format!("Copy as Markdown Links copied {markdown:?}"));
    }
    println!("The file's link was copied, plain and as [{file}](...).");
    Ok(())
}

/// Sends a text file with a line and copies its contents from the
/// message's menu.
fn copy_file_contents(phoenix: &Phoenix, captures: &Path) -> Result {
    let _saved = crate::clipboard::Saved::take();
    let stamp = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |time| time.as_secs());
    let file = format!("contents-{stamp}.txt");
    let contents = format!("file contents check {stamp}\nsecond line\n");
    let (line, lines) = send_a_file(phoenix, captures, "contents", &file, contents.as_bytes(), "file contents check")?;
    let window = screen::find_window(phoenix.pid).ok_or("Phoenix's window is gone")?;
    let at = file_under(&lines, &line, &file)?;
    let before = crate::clipboard::text();
    click_in_menu(window, captures, "contents", at, None, "Copy File Contents")?;
    let copied = copied(&before)?;
    if copied.replace("\r\n", "\n") != contents {
        return Err(format!("Copy File Contents copied {copied:?}, not the file's text"));
    }
    println!("The file's two lines were copied.");
    Ok(())
}

/// Sends a text file with a line, clicks Download All Attachments on its
/// menu, saves into the captures from the Save As dialog, and checks the
/// saved file is the one sent.
fn download_all_attachments(phoenix: &Phoenix, captures: &Path) -> Result {
    let stamp = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |time| time.as_secs());
    let file = format!("download-{stamp}.txt");
    let contents = format!("download check {stamp}\n");
    let (line, lines) = send_a_file(phoenix, captures, "download", &file, contents.as_bytes(), "download check")?;
    let window = screen::find_window(phoenix.pid).ok_or("Phoenix's window is gone")?;
    click_in_menu(window, captures, "download", file_under(&lines, &line, &file)?, None, "Download All Attachments")?;
    let (dialog, _) = plugin_window(phoenix, captures, "Save As", "download-dialog")?;
    let Some(name_box) = screen::file_name_box(dialog) else {
        screen::press_button(dialog, "Cancel");
        return Err("the Save As dialog has no file name box; see download-dialog.bmp".into());
    };
    let suggested = screen::text_of(name_box);
    if !suggested.starts_with("download-") {
        screen::press_button(dialog, "Cancel");
        return Err(format!("the dialog suggests {suggested:?}, not the file's name"));
    }
    // Typed, as in the export check, so nothing lands in a folder of the
    // user's.
    let path = captures.join(format!("saved-{file}"));
    let typed = path.display().to_string();
    screen::clear_text(name_box);
    screen::type_text(name_box, &typed);
    thread::sleep(Duration::from_secs(1));
    if screen::text_of(name_box) != typed {
        screen::press_button(dialog, "Cancel");
        return Err("the file name did not take; cancelled".into());
    }
    screen::press_enter(name_box);
    let deadline = Instant::now() + Duration::from_secs(10);
    let saved = loop {
        match std::fs::read(&path) {
            Ok(bytes) => break bytes,
            Err(_) if Instant::now() < deadline => thread::sleep(Duration::from_millis(250)),
            Err(error) => {
                if let Some(dialog) = screen::find_titled(phoenix.pid, "Save As") {
                    screen::press_button(dialog, "Cancel");
                }
                return Err(format!("nothing was saved at {}: {error}", path.display()));
            }
        }
    };
    if saved != contents.as_bytes() {
        return Err(format!("the saved file holds {:?}, not the file sent", String::from_utf8_lossy(&saved)));
    }
    println!("The sent file was downloaded and saved as it was sent.");
    Ok(())
}

/// Sends a ZIP archive of two files with a line, clicks Show ZIP Contents
/// on its menu and checks the dialog lists both.
/// Finds a server emoji in Phoenix's emoji picker, copies it with
/// Phoenix's own Copy Emoji, sends it after a stamped line in the @Protonn
/// DM, and copies its markdown from the emoji's menu.
fn copy_emoji_markdown(phoenix: &Phoenix, captures: &Path) -> Result {
    let _saved = crate::clipboard::Saved::take();
    let window = open_the_test_dm(phoenix, captures, "emoji")?;
    // The emoji button is the fourth of the message box's five.
    let size = screen::capture(window)?;
    screen::click(window, size.width - 86, size.height - 45);
    thread::sleep(Duration::from_secs(3));
    screen::type_text(window, "smile");
    thread::sleep(Duration::from_secs(3));
    let picker = screen::capture(window)?;
    picker.save(&captures.join("emoji-picker.bmp"));
    let shown = screen::read_text(&picker)?;
    // The footer names the first result and its server; the result is a
    // server emoji when it says where it is from.
    let close = |window| {
        screen::press_escape(window);
        thread::sleep(Duration::from_secs(1));
    };
    let footer = shown.iter().find(|line| line.text.starts_with(':') && line.text.ends_with(':') && line.text.len() > 2);
    let from = shown.iter().any(|line| line.text.starts_with("from "));
    let tab = shown.iter().find(|line| line.text == "Emoji");
    let (Some(footer), true, Some(tab)) = (footer, from, tab) else {
        close(window);
        return Err("the emoji picker's first result for \"smile\" is not a server emoji; see emoji-picker.bmp".into());
    };
    let name = footer.text.trim_matches(':').to_owned();
    // The first result is above the footer's emoji, below the tabs and the
    // search box.
    let cell = (footer.x - 21, tab.center().1 + 110);
    let before = crate::clipboard::text();
    click_in_menu(window, captures, "emoji-picker", cell, Some("Copy Emoji"), "Copy Emoji ID")?;
    let id = copied(&before)?;
    close(window);
    if id.is_empty() || !id.bytes().all(|byte| byte.is_ascii_digit()) {
        return Err(format!("Copy Emoji ID copied {id:?}"));
    }
    // The emoji goes last, after the stamp, so it is right of the line.
    let stamp = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |time| time.as_secs());
    let markdown = format!("<:{name}:{id}>");
    screen::type_text(window, &format!("emoji check {stamp} {markdown}"));
    thread::sleep(Duration::from_secs(1));
    screen::press_enter(window);
    thread::sleep(Duration::from_secs(12));
    let (_, lines) = at_present(window, captures, "emoji-sent")?;
    let sent = lines
        .iter()
        .filter(|line| line.text.contains(&stamp.to_string()))
        .max_by_key(|line| line.y)
        .ok_or("the emoji's line is not shown; see emoji-sent.bmp")?;
    let at = (sent.right + 16, sent.center().1);
    let before = crate::clipboard::text();
    click_in_menu(window, captures, "emoji", at, None, "Copy Emoji Markdown")?;
    let copied = copied(&before)?;
    if copied != markdown {
        return Err(format!("Copy Emoji Markdown copied {copied:?}, not {markdown:?}"));
    }
    println!("The emoji's markdown was copied: <:{name}:...>.");
    Ok(())
}

fn show_zip_contents(phoenix: &Phoenix, captures: &Path) -> Result {
    let stamp = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |time| time.as_secs());
    let file = format!("archive-{stamp}.zip");
    let files = vec![("readme.txt".to_owned(), b"zip preview check\n".to_vec()), ("data/numbers.csv".to_owned(), b"1,2,3\n".to_vec())];
    let archive = protonncord_plugin_kit::zip::stored(&files).ok_or("cannot make the archive")?;
    let (line, lines) = send_a_file(phoenix, captures, "zip", &file, &archive, "zip preview check")?;
    let window = screen::find_window(phoenix.pid).ok_or("Phoenix's window is gone")?;
    click_in_menu(window, captures, "zip", file_under(&lines, &line, &file)?, None, "Show ZIP Contents")?;
    let (dialog, shown) = plugin_window(phoenix, captures, &file, "zip-dialog")?;
    // As the window copies it, which is not misread.
    let read = match text_of_plugin_window(phoenix, dialog) {
        Some(text) if !text.is_empty() => squeezed(&text),
        _ => shown.iter().map(|shown| squeezed(&shown.text)).collect(),
    };
    press(phoenix, dialog, &file, "Close")?;
    for wanted in ["readme.txt", "data/numbers.csv", "2files"] {
        if !read.contains(wanted) {
            return Err(format!("the dialog does not read {wanted:?} but {read:?}; see zip-dialog.bmp"));
        }
    }
    println!("The dialog lists the archive's two files.");
    Ok(())
}

/// Opens the menu of the message drawn at `at`, a message's with text,
/// and checks it has no `item`.
fn menu_lacks(window: HWND, captures: &Path, name: &str, (x, y): (i32, i32), item: &str) -> Result {
    screen::right_click(window, x, y);
    thread::sleep(Duration::from_secs(2));
    let menu = screen::capture(window)?;
    menu.save(&captures.join(format!("{name}-menu.bmp")));
    let mut shown = screen::read_text(&menu)?;
    shown.extend(open_more(window, captures, name, &shown)?);
    let shown: Vec<String> = shown.iter().map(|shown| squeezed(&shown.text)).collect();
    screen::press_escape(window);
    thread::sleep(Duration::from_secs(1));
    if !shown.iter().any(|text| text.contains("copytext")) {
        return Err(format!("the message's menu did not open; see {name}-menu.bmp"));
    }
    if shown.iter().any(|text| text.contains(&squeezed(item))) {
        return Err(format!("{item} shows on a message it is not for; see {name}-menu.bmp"));
    }
    Ok(())
}

/// Where the sent `file`'s card is drawn under the sent `line`, which is
/// its message's text.
fn file_under(lines: &[screen::Line], line: &str, file: &str) -> Result<(i32, i32)> {
    let stamp = line.rsplit(' ').next().unwrap_or_default();
    let sent = lines
        .iter()
        .filter(|shown| shown.text.contains(stamp))
        .max_by_key(|shown| shown.y)
        .ok_or_else(|| format!("\"{line}\" is not shown as sent"))?;
    let card = lines
        .iter()
        .filter(|shown| shown.y > sent.y && shows_file(&shown.text, file))
        .min_by_key(|shown| shown.y)
        .ok_or_else(|| format!("{file} is not shown under the line"))?;
    Ok(card.center())
}

/// Whether text read off the screen shows `file`, named `{kind}-{stamp}.{ext}`.
/// The small type of file names reads unreliably, so only the stamp counts,
/// and in a word with digits the letters OCR mistakes for them count as
/// those digits: `179650SOOO` is `1796505000`.
pub(crate) fn shows_file(text: &str, file: &str) -> bool {
    let stamp: String = file.chars().filter(char::is_ascii_digit).collect();
    if stamp.is_empty() {
        return false;
    }
    let digits: String = text.chars().filter(char::is_ascii_digit).collect();
    digits.contains(&stamp)
        || text.split(|c: char| !c.is_ascii_alphanumeric()).any(|word| {
            word.chars().filter(char::is_ascii_digit).count() >= 3
                && word
                    .chars()
                    .filter_map(|c| match c {
                        'O' | 'o' => Some('0'),
                        'S' | 's' => Some('5'),
                        'I' | 'l' => Some('1'),
                        'B' => Some('8'),
                        c if c.is_ascii_digit() => Some(c),
                        _ => None,
                    })
                    .collect::<String>()
                    .contains(&stamp)
        })
}

/// Waits for the clipboard to hold text other than `before`.
fn copied(before: &Option<String>) -> Result<String> {
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        match crate::clipboard::text() {
            Some(text) if Some(&text) != before.as_ref() => return Ok(text),
            _ if Instant::now() > deadline => return Err("nothing new was copied".into()),
            _ => thread::sleep(Duration::from_millis(250)),
        }
    }
}

/// A capture of a plugin's window: with Phoenix's own under it, where it is
/// drawn over that, and by itself where it is one of Windows' own.
fn window_and_all(window: HWND) -> Result<screen::Capture> {
    screen::capture(screen::owner(window).filter(|_| screen::is_surface(window)).unwrap_or(window))
}

/// What a plugin's window reads, in its own pixels.
fn read_plugin_window(window: HWND) -> Result<Vec<screen::Line>> {
    let capture = screen::capture(window)?;
    if !screen::is_surface(window) {
        return screen::read_text(&capture);
    }
    // Enlarged: its text is small, and OCR of the whole drops some of it.
    screen::read_text_in(&capture, (0, 0, capture.width, capture.height), 2)
}

/// The text a plugin's window shows, as it copies it with Ctrl+C.
fn text_of_plugin_window(phoenix: &Phoenix, window: HWND) -> Option<String> {
    const VK_C: usize = 0x43;
    const SCAN_C: isize = 0x2E;
    if !screen::is_surface(window) {
        return screen::dialog_text(window);
    }
    let _saved = crate::clipboard::Saved::take();
    crate::clipboard::empty();
    screen::press_with_control(phoenix.pid, window, VK_C, SCAN_C).ok()?;
    crate::clipboard::text()
}

/// Types in the line a plugin's window asks for, and checks that it is
/// edited as Discord's own fields are: what is selected is typed over, and
/// an emoji, as Windows' panel gives one, is one character. It holds `text`
/// after.
fn edit_in_plugin_window(phoenix: &Phoenix, window: HWND, text: &str) -> Result {
    const VK_A: usize = 0x41;
    const SCAN_A: isize = 0x1E;
    const EMOJI: &str = "\u{1f600}";
    let holds = |wanted: &str| -> Result {
        screen::press_with_control(phoenix.pid, window, VK_A, SCAN_A)?;
        let held = text_of_plugin_window(phoenix, window);
        if held.as_deref() != Some(wanted) {
            return Err(format!("the line holds {held:?}, not {wanted:?}"));
        }
        Ok(())
    };
    screen::type_in_dialog(window, "to be typed over");
    holds("to be typed over")?;
    screen::type_in_dialog(window, text);
    screen::compose(window, EMOJI)?;
    thread::sleep(Duration::from_millis(500));
    holds(&format!("{text}{EMOJI}"))?;
    // Typed over again: a Backspace takes the emoji whole.
    screen::type_in_dialog(window, text);
    screen::compose(window, EMOJI)?;
    thread::sleep(Duration::from_millis(500));
    screen::press_backspace(window, 1);
    thread::sleep(Duration::from_millis(500));
    holds(text)
}

/// Makes Phoenix wide, then as small as it goes, with the plugin's window
/// `opened` in it, and checks that all of that is in it each time, with its
/// `buttons`; then as large as it was again.
fn in_other_sizes(window: HWND, opened: HWND, captures: &Path, name: &str, buttons: &[&str]) -> Result {
    let before = screen::capture(window)?;
    let mut seen = Ok(());
    for (size, width, height) in [("wide", 1600, 900), ("small", 300, 300)] {
        let (width, height) = screen::resize(window, width, height);
        thread::sleep(Duration::from_secs(3));
        let file = format!("{name}-{size}.bmp");
        let shown = screen::capture(window)?;
        shown.save(&captures.join(&file));
        let place = screen::surface_rect(window, opened).ok_or("the plugin's window is gone")?;
        println!("In a window {width} by {height}, the plugin's is at {place:?}.");
        let read: Vec<String> = read_plugin_window(opened)?.iter().map(|line| crate::e2e::loose(&line.text)).collect();
        if place.0 < 0 || place.1 < 0 || place.2 > shown.width || place.3 > shown.height {
            seen = Err(format!("the plugin's window is not all in Phoenix's; see {file}"));
        } else if let Some(button) = buttons.iter().find(|button| !read.contains(&crate::e2e::loose(button))) {
            seen = Err(format!("the plugin's window has no \"{button}\"; see {file}"));
        }
        if seen.is_err() {
            break;
        }
    }
    screen::resize(window, before.width, before.height);
    thread::sleep(Duration::from_secs(3));
    seen
}

/// Does what should end the plugin's window, `by` name, and checks that it
/// closed. Phoenix can take input meanwhile, as it can for a person, and so
/// has the keyboard again after it.
fn ended(phoenix: &Phoenix, window: HWND, title: &str, by: &str, act: impl FnOnce()) -> Result {
    let under = screen::owner(window).filter(|_| screen::is_surface(window));
    if let Some(under) = under {
        screen::enable(under, true);
    }
    act();
    // Phoenix takes the keyboard back in its own time, on a busy PC.
    let deadline = Instant::now() + Duration::from_secs(10);
    let mut open = true;
    while open && Instant::now() < deadline {
        thread::sleep(Duration::from_millis(250));
        open = screen::find_titled(phoenix.pid, title).is_some();
    }
    thread::sleep(Duration::from_secs(1));
    if let Some(under) = under {
        screen::enable(under, false);
    }
    if open { Err(format!("the window stayed open after {by}")) } else { Ok(()) }
}

/// Closes the plugin's window as its corner does: by the cross in it, or
/// one of Windows' own by a request to.
fn shut(phoenix: &Phoenix, window: HWND, title: &str) -> Result {
    if !screen::is_surface(window) {
        screen::close(window);
        thread::sleep(Duration::from_secs(1));
        return Ok(());
    }
    // The cross is level with the title, a little nearer the card's right
    // edge than the title is to its left.
    let lines = read_plugin_window(window)?;
    let heading = lines.iter().min_by_key(|line| line.y).ok_or("the plugin's window reads nothing")?;
    let (x, y) = (screen::capture(window)?.width - heading.x * 7 / 6, heading.center().1);
    ended(phoenix, window, title, "its cross was clicked", || screen::click(window, x, y))
}

/// Waits for the plugin's window titled `title`, saves a capture of it and
/// returns it with what it reads.
pub(crate) fn plugin_window(phoenix: &Phoenix, captures: &Path, title: &str, name: &str) -> Result<(HWND, Vec<screen::Line>)> {
    let deadline = Instant::now() + Duration::from_secs(15);
    let window = loop {
        if let Some(window) = screen::find_titled(phoenix.pid, title) {
            break window;
        }
        if Instant::now() > deadline {
            return Err(format!("no window titled \"{title}\" opened"));
        }
        thread::sleep(Duration::from_millis(250));
    };
    thread::sleep(Duration::from_secs(1));
    window_and_all(window)?.save(&captures.join(format!("{name}.bmp")));
    let lines = read_plugin_window(window)?;
    // It says whose it is, whatever the plugin calls it.
    if screen::is_surface(window) && !lines.iter().any(|line| squeezed(&line.text).ends_with("plugin")) {
        let read: Vec<&str> = lines.iter().map(|line| line.text.as_str()).collect();
        return Err(format!("the \"{title}\" window does not say whose it is; it reads {read:?}"));
    }
    Ok((window, lines))
}

/// Presses `button` in the plugin's window and checks that it closed.
fn press(phoenix: &Phoenix, window: HWND, title: &str, button: &str) -> Result {
    let missing = || format!("the window has no \"{button}\" button");
    if !screen::is_surface(window) {
        if !screen::press_button(window, button) {
            return Err(missing());
        }
        return ended(phoenix, window, title, button, || ());
    }
    // The buttons are at the card's foot, under everything else on it. OCR
    // leaves out a short label at one size that it reads at another.
    let card = screen::capture(window)?;
    let mut found = None;
    for zoom in [3, 2, 4] {
        let foot = (0, card.height / 2, card.width, card.height);
        let lines = screen::read_text_in(&card, foot, zoom)?;
        let labels = lines.iter().filter(|line| crate::e2e::loose(&line.text) == crate::e2e::loose(button));
        found = labels.max_by_key(|line| line.y).map(screen::Line::center);
        if found.is_some() {
            break;
        }
    }
    let (x, y) = found.ok_or_else(missing)?;
    ended(phoenix, window, title, button, || screen::click(window, x, y))
}

/// Copies a sent line's timestamp from its menu and checks the clipboard
/// holds Discord's markdown for about when it was sent.
fn copy_a_timestamp(phoenix: &Phoenix, captures: &Path) -> Result {
    let _saved = crate::clipboard::Saved::take();
    let before = crate::clipboard::text();
    let line = pick_from_a_message_menu(phoenix, captures, "timestamp", "timestamp check", "Copy Timestamp")?;
    let sent: u64 = line.rsplit(' ').next().and_then(|stamp| stamp.parse().ok()).unwrap_or_default();
    let text = copied(&before)?;
    let seconds: u64 = text
        .strip_prefix("<t:")
        .and_then(|rest| rest.strip_suffix(":f>"))
        .and_then(|seconds| seconds.parse().ok())
        .ok_or_else(|| format!("the clipboard holds {text:?}, not a timestamp"))?;
    // The stamp is taken before the line is typed and sent.
    if !(sent..sent + 60).contains(&seconds) {
        return Err(format!("copied {text} for a line sent at {sent}"));
    }
    println!("Copied {text} for a line sent at {sent}.");
    Ok(())
}

/// The colour of the border Phoenix draws around a reaction the account
/// made (`reaction-border-reacted-default`).
const REACTED: [u8; 3] = [0x58, 0x65, 0xf2];

/// Where the pill of a reaction the account made is, under the shown line
/// that holds `stamp`: the middle of the pixels in its border colour.
fn own_reaction(capture: &screen::Capture, stamp: &str) -> Result<Option<(i32, i32)>> {
    let lines = screen::read_text(capture)?;
    let line = lines
        .iter()
        .filter(|line| line.text.contains(stamp))
        .max_by_key(|line| line.y)
        .ok_or_else(|| format!("the line with {stamp} is not shown"))?;
    let near = |pixel: [u8; 3]| pixel.iter().zip(REACTED).all(|(&have, want)| have.abs_diff(want) <= 24);
    let mut found = Vec::new();
    for y in line.bottom..(line.bottom + 60).min(capture.height) {
        for x in (line.x - 20).max(0)..(line.x + 200).min(capture.width) {
            if near(capture.pixel(x, y)) {
                found.push((x, y));
            }
        }
    }
    if found.len() < 20 {
        return Ok(None);
    }
    let (sum_x, sum_y) = found.iter().fold((0i64, 0i64), |(a, b), &(x, y)| (a + i64::from(x), b + i64::from(y)));
    let count = found.len() as i64;
    Ok(Some(((sum_x / count) as i32, (sum_y / count) as i32)))
}

/// Reacts to a sent line with Husk from its menu, checks the reaction is
/// shown as the account's, then takes it off again by clicking it.
fn react_from_the_menu(phoenix: &Phoenix, captures: &Path) -> Result {
    // The item ends with the emoji, which is read as a sign or not at all.
    let line = pick_from_a_message_menu(phoenix, captures, "husk", "husk check", "React With")?;
    let stamp = line.rsplit(' ').next().unwrap_or_default().to_owned();
    let window = screen::find_window(phoenix.pid).ok_or("Phoenix's window is gone")?;
    // Away from the line, so the hover bar does not cover the pill.
    screen::hover(window, 20, 300);
    thread::sleep(Duration::from_secs(4));
    let reacted = screen::capture(window)?;
    reacted.save(&captures.join("husk-reacted.bmp"));
    let (x, y) = own_reaction(&reacted, &stamp)?.ok_or("no reaction of the account's is shown under the line; see husk-reacted.bmp")?;
    println!("The account's reaction is shown under the line at {x},{y}.");
    screen::click(window, x, y);
    screen::hover(window, 20, 300);
    thread::sleep(Duration::from_secs(4));
    let removed = screen::capture(window)?;
    removed.save(&captures.join("husk-removed.bmp"));
    if own_reaction(&removed, &stamp)?.is_some() {
        return Err("the reaction is still shown after clicking it; see husk-removed.bmp".into());
    }
    println!("Clicking the reaction took it off again.");
    Ok(())
}

/// How much of the band under the shown line holding `stamp` is in bright
/// colour, as a sticker is: chat's text is white or grey and its
/// background dark.
fn colour_under(capture: &screen::Capture, lines: &[screen::Line], stamp: &str) -> Result<f64> {
    let line = lines
        .iter()
        .filter(|line| line.text.contains(stamp))
        .max_by_key(|line| line.y)
        .ok_or_else(|| format!("the line with {stamp} is not shown"))?;
    let (mut colour, mut all) = (0u32, 0u32);
    for y in (line.bottom..(line.bottom + 180).min(capture.height)).step_by(2) {
        for x in ((line.x - 10).max(0)..(line.x + 200).min(capture.width)).step_by(2) {
            let [r, g, b] = capture.pixel(x, y);
            let (high, low) = (r.max(g).max(b), r.min(g).min(b));
            all += 1;
            colour += u32::from(high > 120 && high - low > 60);
        }
    }
    Ok(f64::from(colour) / f64::from(all.max(1)))
}

/// Sends a stamped line, then the standard sticker Wave under it. Checks
/// the line's own menu has no Block Sticker, blocks the sticker from its
/// menu and checks it is gone with a line naming it, then unblocks it and
/// checks it is back.
fn block_a_sticker(phoenix: &Phoenix, captures: &Path) -> Result {
    let window = open_the_test_dm(phoenix, captures, "sticker")?;
    let (line, _) = send_another(window, captures, "sticker", "sticker check")?;
    let stamp = line.rsplit(' ').next().unwrap_or_default().to_owned();
    // The sticker button is the third of the message box's five, at a fixed
    // distance from the window's bottom right.
    let size = screen::capture(window)?;
    screen::click(window, size.width - 125, size.height - 45);
    thread::sleep(Duration::from_secs(3));
    screen::type_text(window, "wave");
    thread::sleep(Duration::from_secs(3));
    let picker = screen::capture(window)?;
    picker.save(&captures.join("sticker-picker.bmp"));
    let read: String = screen::read_text(&picker)?.iter().map(|shown| squeezed(&shown.text)).collect();
    if !read.contains("fromcheerfulchoco") {
        screen::press_key(window, 0x1b, 0x01);
        return Err("the sticker picker does not offer Wave from Cheerful Choco; see sticker-picker.bmp".into());
    }
    screen::press_enter(window);
    thread::sleep(Duration::from_secs(8));
    let (capture, lines) = at_present(window, captures, "sticker-shown")?;
    let before = colour_under(&capture, &lines, &stamp)?;
    if before < 0.05 {
        return Err(format!("no sticker is shown under the line ({:.1}%); see sticker-shown.bmp", before * 100.0));
    }
    let sent = lines.iter().filter(|shown| shown.text.contains(&stamp)).max_by_key(|shown| shown.y).ok_or("the line is gone")?;
    // The line is a message of its own, without a sticker: its menu has no
    // Block Sticker.
    menu_lacks(window, captures, "sticker-text", sent.center(), "Block Sticker")?;
    pick_from_the_menu_at(window, captures, "sticker-block", (sent.x + 80, sent.bottom + 80), "Block Sticker")?;
    thread::sleep(Duration::from_secs(3));
    let (capture, lines) = at_present(window, captures, "sticker-blocked")?;
    let blocked = colour_under(&capture, &lines, &stamp)?;
    if blocked > before / 4.0 {
        return Err(format!("the sticker is still shown ({:.1}%, was {:.1}%); see sticker-blocked.bmp", blocked * 100.0, before * 100.0));
    }
    let named = below(&lines, &stamp)?
        .into_iter()
        .find(|next| next.text.contains("Blocked sticker"))
        .ok_or("no line under the sent one reads \"Blocked sticker\"; see sticker-blocked.bmp")?;
    if !named.text.contains("Wave") {
        return Err(format!("the line reads \"{}\", not the sticker's name", named.text));
    }
    // The plugin's page lists it, with Unblock.
    let page = crate::e2e::plugin_page(phoenix, window, captures, "StickerBlocker", |text| text == "Wave", "sticker-page")?;
    if !page.iter().any(|shown| shown.text == "Unblock") {
        return Err("the page lists Wave without Unblock; see sticker-page.bmp".into());
    }
    screen::press_key(window, 0x1b, 0x01);
    thread::sleep(Duration::from_secs(3));
    let (_, lines) = at_present(window, captures, "sticker-closed")?;
    let named = below(&lines, &stamp)?
        .into_iter()
        .find(|next| next.text.contains("Blocked sticker"))
        .ok_or("the chat is not shown again after the page; see sticker-closed.bmp")?;
    pick_from_the_menu_at(window, captures, "sticker-unblock", named.center(), "Block or Unblock Sticker")?;
    thread::sleep(Duration::from_secs(3));
    let (capture, lines) = at_present(window, captures, "sticker-back")?;
    let back = colour_under(&capture, &lines, &stamp)?;
    if back < before / 2.0 {
        return Err(format!("the sticker did not come back ({:.1}%, was {:.1}%); see sticker-back.bmp", back * 100.0, before * 100.0));
    }
    println!("The sticker under the line: {:.1}%, blocked {:.1}%, back {:.1}%.", before * 100.0, blocked * 100.0, back * 100.0);
    Ok(())
}

/// Opens View Raw on a sent line with markdown in it, checks the window
/// shows it, and copies its text exactly as written.
fn view_a_raw_message(phoenix: &Phoenix, captures: &Path) -> Result {
    const TITLE: &str = "Raw message";
    let _saved = crate::clipboard::Saved::take();
    let before = crate::clipboard::text();
    let line = pick_from_a_message_menu(phoenix, captures, "raw", "view raw check **bold**", "View Raw")?;
    let (window, lines) = plugin_window(phoenix, captures, TITLE, "raw-window")?;
    // OCR splits the window's small text at random, so it is read as one.
    // What it reads is never printed: the data holds the DM's channel ID.
    let read: String = lines.iter().map(|shown| squeezed(&shown.text)).collect();
    for wanted in ["content:", "\"global_name\":"] {
        if !read.contains(wanted) {
            return Err(format!("the window does not show {wanted}; see raw-window.bmp"));
        }
    }
    // In the smallest window there is no room for all of it: the rest comes
    // with the wheel, under the title.
    if let Some(under) = screen::owner(window).filter(|_| screen::is_surface(window)) {
        let before = screen::capture(under)?;
        screen::resize(under, 300, 300);
        thread::sleep(Duration::from_secs(3));
        window_and_all(window)?.save(&captures.join("raw-window-small.bmp"));
        let top: String = read_plugin_window(window)?.iter().map(|shown| squeezed(&shown.text)).collect();
        let card = screen::capture(window)?;
        screen::scroll(window, card.width / 2, card.height / 2, -10);
        thread::sleep(Duration::from_secs(1));
        window_and_all(window)?.save(&captures.join("raw-window-scrolled.bmp"));
        let foot: String = read_plugin_window(window)?.iter().map(|shown| squeezed(&shown.text)).collect();
        screen::resize(under, before.width, before.height);
        thread::sleep(Duration::from_secs(3));
        if !top.contains("content:") || top.contains("\"timestamp\"") {
            return Err("the smallest window does not show the start of the text alone; see raw-window-small.bmp".into());
        }
        if foot.contains("content:") || !foot.contains("\"timestamp\"") || !foot.contains(&squeezed(TITLE)) {
            return Err("the text did not scroll to its end under the title; see raw-window-scrolled.bmp".into());
        }
    }
    press(phoenix, window, TITLE, "Copy Content")?;
    let text = copied(&before)?;
    if text != line {
        return Err(format!("copied {text:?}, not the line as written, {line:?}"));
    }
    println!("View Raw showed the line and copied it as written: {text:?}.");
    Ok(())
}

/// Sends a line with Base64 in it, decodes it from its menu, checks the
/// window shows the decoded text, and copies it.
fn decode_a_message(phoenix: &Phoenix, captures: &Path) -> Result {
    const TITLE: &str = "Decoded Base64";
    const DECODED: &str = "hello from base64";
    let _saved = crate::clipboard::Saved::take();
    let before = crate::clipboard::text();
    pick_from_a_message_menu(phoenix, captures, "base64", "base64 check aGVsbG8gZnJvbSBiYXNlNjQ=", "Decode Base64")?;
    let (window, lines) = plugin_window(phoenix, captures, TITLE, "base64-window")?;
    let read: String = lines.iter().map(|shown| squeezed(&shown.text)).collect();
    if !read.contains(&squeezed(DECODED)) {
        return Err(format!("the window does not show \"{DECODED}\"; see base64-window.bmp"));
    }
    press(phoenix, window, TITLE, "Copy")?;
    let text = copied(&before)?;
    if !text.lines().any(|line| line == DECODED) {
        return Err(format!("copied {text:?}, not \"{DECODED}\""));
    }
    println!("Decode Base64 showed and copied {DECODED:?}.");
    Ok(())
}

/// Types `:smi` in the @Protonn DM with NoServerEmojis on, then again with
/// it off: on, the list offers standard emojis only; off, it offers more.
fn type_an_emoji_name(phoenix: &Phoenix, captures: &Path) -> Result {
    let window = open_the_test_dm(phoenix, captures, "emoji")?;
    let on = emoji_list(window, captures, "emoji-on", "smi")?;
    if !message_box_empty(window, captures, "emoji-on-cleared")? {
        return Err("the message box did not clear".into());
    }
    switch_off(phoenix, captures, "protonncord.no-server-emojis", "emoji autocomplete shows server emojis again")?;
    let off = emoji_list(window, captures, "emoji-off", "smi")?;
    if !message_box_empty(window, captures, "emoji-off-cleared")? {
        return Err("the message box did not clear".into());
    }
    println!("emoji list with the plugin: {on:?}");
    println!("emoji list without it: {off:?}");
    if !on.iter().any(|line| line.to_lowercase().contains("smile")) {
        return Err("with the plugin on, the list offers no standard smile".into());
    }
    if !off.iter().any(|line| !on.contains(line)) {
        return Err("without the plugin, the list offers nothing it left out".into());
    }
    Ok(())
}

/// Opens the GIF picker beside the @Protonn message box, opens Trending
/// GIFs and picks the first. With GifPaste on, its link must be in the
/// message box and nothing sent. Clears the box, then switches the plugin
/// off.
fn pick_a_gif(phoenix: &Phoenix, captures: &Path) -> Result {
    let window = open_the_test_dm(phoenix, captures, "gif")?;
    let (field, buttons) = crate::live::composer_row(&screen::capture(window)?)?;
    // Gift, GIF, sticker, emoji and apps.
    let [_, (left, right), _, _, _] = buttons[..] else {
        return Err(format!("the composer's row has {} buttons, not 5", buttons.len()));
    };
    let y = field.center().1;
    screen::click(window, (left + right) / 2, y);
    thread::sleep(Duration::from_secs(4));
    let capture = screen::capture(window)?;
    capture.save(&captures.join("gif-picker.bmp"));
    let lines = screen::read_text(&capture)?;
    // The Trending GIFs tile's title sits on its GIF, which OCR may not
    // read; the tile is the one right of Favourites, above the right-hand
    // column of category tiles.
    let (x, y_trending) = match lines.iter().find(|line| line.text.contains("Trending")) {
        Some(trending) => trending.center(),
        None => {
            let favourites = lines.iter().find(|line| line.text.contains("Favourites")).ok_or("the GIF picker shows no Trending GIFs")?;
            let (x_favourites, y_favourites) = favourites.center();
            let column = lines
                .iter()
                .filter(|line| line.y > favourites.bottom + 20 && line.center().0 > x_favourites + 100)
                .min_by_key(|line| line.y)
                .ok_or("the GIF picker shows no Trending GIFs")?;
            (column.center().0, y_favourites)
        }
    };
    screen::click(window, x, y_trending);
    thread::sleep(Duration::from_secs(5));
    let capture = screen::capture(window)?;
    capture.save(&captures.join("gif-trending.bmp"));
    let lines = screen::read_text(&capture)?;
    let heading = lines.iter().find(|line| line.text.contains("Trending")).ok_or("Trending GIFs did not open")?;
    // The first GIF is under the heading, on the left; its star is on the right.
    screen::hover(window, heading.x + 20, heading.bottom + 110);
    thread::sleep(Duration::from_millis(500));
    screen::click(window, heading.x + 20, heading.bottom + 110);
    phoenix.wait_for_log("a picked GIF's link goes into the message box", 1, Duration::from_secs(10))?;
    thread::sleep(Duration::from_secs(2));
    let picked = screen::capture(window)?;
    picked.save(&captures.join("gif-picked.bmp"));
    let mut pieces: Vec<_> = screen::read_text(&picked)?
        .into_iter()
        .filter(|line| (line.y - y).abs() < 30 && line.x >= field.x - 10 && line.right < left)
        .collect();
    // OCR may split the link, so its pieces go left to right.
    pieces.sort_by_key(|line| line.x);
    let in_the_box: String = pieces.into_iter().map(|line| line.text).collect();
    let in_the_box = squeezed(&in_the_box);
    println!("the message box reads {in_the_box:?}");
    if !in_the_box.starts_with("https://") || !in_the_box.contains("/gifs/") {
        return Err(format!("the message box reads {in_the_box:?}, not a GIF's link"));
    }
    if !message_box_empty(window, captures, "gif-cleared")? {
        return Err("the message box did not clear".into());
    }
    switch_off(phoenix, captures, "protonncord.gif-paste", "picked GIFs are sent again")
}

/// Opens the sticker picker beside the @Protonn message box and picks the
/// first sticker. With StickerPaste on, the picker must close with the
/// sticker's link in the message box and nothing sent. Clears the box,
/// then switches the plugin off.
fn pick_a_sticker(phoenix: &Phoenix, captures: &Path) -> Result {
    let window = open_the_test_dm(phoenix, captures, "sticker")?;
    let (field, buttons) = crate::live::composer_row(&screen::capture(window)?)?;
    // Gift, GIF, sticker, emoji and apps.
    let [_, _, (left, right), _, _] = buttons[..] else {
        return Err(format!("the composer's row has {} buttons, not 5", buttons.len()));
    };
    let y = field.center().1;
    screen::click(window, (left + right) / 2, y);
    thread::sleep(Duration::from_secs(5));
    let capture = screen::capture(window)?;
    capture.save(&captures.join("sticker-picker.bmp"));
    let lines = screen::read_text(&capture)?;
    let search = lines.iter().find(|line| line.text.contains("perfect sticker")).ok_or("the sticker picker did not open")?;
    // The first sticker, under the search box and the first row's heading.
    let (x, y_sticker) = (search.x + 75, search.y + 120);
    println!("picking the sticker at {x},{y_sticker}, under {:?} at {},{}", search.text, search.x, search.y);
    screen::hover(window, x, y_sticker);
    thread::sleep(Duration::from_millis(500));
    screen::click(window, x, y_sticker);
    thread::sleep(Duration::from_secs(2));
    screen::capture(window)?.save(&captures.join("sticker-clicked.bmp"));
    phoenix.wait_for_log("a picked sticker's link goes into the message box", 1, Duration::from_secs(10))?;
    phoenix.wait_for_log("characters into the message box", 1, Duration::from_secs(10))?;
    thread::sleep(Duration::from_secs(2));
    let picked = screen::capture(window)?;
    picked.save(&captures.join("sticker-picked.bmp"));
    let lines = screen::read_text(&picked)?;
    if lines.iter().any(|line| line.text.contains("perfect sticker")) {
        return Err("the sticker picker is still open".into());
    }
    // The link may wrap onto a second line above the first.
    let in_the_box: String = lines
        .into_iter()
        .filter(|line| line.y > y - 60 && line.y < y + 30 && line.x >= field.x - 10 && line.right < left)
        .map(|line| line.text)
        .collect();
    let in_the_box = squeezed(&in_the_box);
    println!("the message box reads {in_the_box:?}");
    if !in_the_box.starts_with("https://media.discordapp.net/stickers/") {
        return Err(format!("the message box reads {in_the_box:?}, not a sticker's link"));
    }
    if !message_box_empty(window, captures, "sticker-cleared")? {
        return Err("the message box did not clear".into());
    }
    switch_off(phoenix, captures, "protonncord.sticker-paste", "picked stickers are sent again")
}

/// Types `:smi` and reads the emoji list that opens above the message box.
fn emoji_list(window: HWND, captures: &Path, name: &str, query: &str) -> Result<Vec<String>> {
    screen::type_text(window, &format!(":{query}"));
    thread::sleep(Duration::from_secs(3));
    let capture = screen::capture(window)?;
    capture.save(&captures.join(format!("{name}.bmp")));
    let lines = screen::read_text(&capture)?;
    let heading = lines
        .iter()
        .find(|line| line.text.to_lowercase().contains("matching"))
        .ok_or_else(|| format!("{name}: no emoji list opened"))?;
    let box_top = capture.height - 120;
    // The names, top to bottom. Phoenix 2498 shows a server emoji's server
    // at the row's right, which OCR may read before the names: only the
    // column under the heading's start is the list.
    let mut names: Vec<&screen::Line> = lines
        .iter()
        .filter(|line| line.y > heading.bottom && line.y < box_top && line.x >= heading.x - 20 && line.x < heading.right)
        .collect();
    names.sort_by_key(|line| line.y);
    Ok(names
        .into_iter()
        .map(|line| line.text.trim().to_owned())
        .filter(|text| !text.is_empty())
        .collect())
}

/// How many of the account's favourite emojis the host read, from its log.
fn favourite_emojis(phoenix: &Phoenix) -> Result<usize> {
    const READ: &str = "read the account's favourites: ";
    phoenix.wait_for_log(READ, 1, Duration::from_secs(60))?;
    let log = phoenix.log();
    let line = log.lines().rev().find(|line| line.contains(READ)).unwrap_or_default();
    // "... N GIFs, N emojis, N stickers"
    line.split(", ")
        .find_map(|part| part.strip_suffix(" emojis"))
        .and_then(|count| count.rsplit(' ').next()?.parse().ok())
        .ok_or_else(|| format!("cannot read the count of favourite emojis from {line:?}"))
}

/// The emoji FavEmojiFirst's check makes a favourite for its run, and the
/// query that finds it, though not first.
const FAVOURITE: &str = "smirk";
const FAVOURITE_QUERY: &str = "smi";

/// Opens the emoji picker beside the @Protonn message box, searches for
/// [`FAVOURITE`], right-clicks the first result and clicks `item` on its
/// menu if it has it. Returns what the menu offered: "Favourite Emoji" or
/// the other. The picker is closed and the message box cleared after.
fn favourite_from_the_picker(window: HWND, captures: &Path, name: &str, item: &str) -> Result<String> {
    let (field, buttons) = crate::live::composer_row(&screen::capture(window)?)?;
    // Gift, GIF, sticker, emoji and apps.
    let [_, _, _, (left, right), _] = buttons[..] else {
        return Err(format!("the composer's row has {} buttons, not 5", buttons.len()));
    };
    let (x, y) = ((left + right) / 2, field.center().1);
    screen::hover(window, x, y);
    thread::sleep(Duration::from_millis(500));
    screen::click(window, x, y);
    thread::sleep(Duration::from_secs(4));
    screen::type_text(window, FAVOURITE);
    thread::sleep(Duration::from_secs(3));
    let capture = screen::capture(window)?;
    capture.save(&captures.join(format!("{name}-picker.bmp")));
    let close = |window| -> Result {
        screen::press_escape(window);
        thread::sleep(Duration::from_secs(1));
        screen::press_escape(window);
        thread::sleep(Duration::from_secs(1));
        if !message_box_empty(window, captures, &format!("{name}-cleared"))? {
            return Err("the message box did not clear".into());
        }
        Ok(())
    };
    let lines = screen::read_text(&capture)?;
    let Some(search) = lines.iter().find(|line| squeezed(&line.text).ends_with(FAVOURITE) && line.y > capture.height / 2) else {
        close(window)?;
        return Err(format!("the picker shows no search for {FAVOURITE}; see {name}-picker.bmp"));
    };
    // The first result is under the search box's left end.
    let (x, y) = (search.x + 51, search.bottom + 58);
    screen::hover(window, x, y);
    thread::sleep(Duration::from_millis(800));
    screen::right_click(window, x, y);
    thread::sleep(Duration::from_secs(2));
    let menu = screen::capture(window)?;
    menu.save(&captures.join(format!("{name}-menu.bmp")));
    let shown: Vec<screen::Line> = screen::read_text(&menu)?.into_iter().filter(|line| line.y > search.y).collect();
    let offered = shown.iter().find(|line| squeezed(&line.text).ends_with("favouriteemoji")).map(|line| line.text.clone());
    let Some(offered) = offered else {
        close(window)?;
        return Err(format!("the emoji's menu offers no Favourite Emoji; see {name}-menu.bmp"));
    };
    if squeezed(&offered) == squeezed(item) {
        click_item(window, captures, name, &shown, item)?;
    }
    close(window)?;
    Ok(offered)
}

/// Makes [`FAVOURITE`] a favourite from the emoji picker beside the
/// @Protonn message box, and types `:<query>` there until the host puts it
/// first; then once more with FavEmojiFirst off, where the list must start
/// with another emoji. The favourite is taken back after, however the
/// check went; the message box is cleared after each step.
fn type_a_favourite_emoji(phoenix: &Phoenix, captures: &Path) -> Result {
    const RAISED: &str = "favourite emojis first in emoji autocomplete";
    println!("The account had {} favourite emojis.", favourite_emojis(phoenix)?);
    let window = open_the_test_dm(phoenix, captures, "fav-emoji")?;
    let offered = favourite_from_the_picker(window, captures, "fav-emoji-add", "Favourite Emoji")?;
    // Already a favourite: left as it was.
    let made = squeezed(&offered) == squeezed("Favourite Emoji");
    let checked = (|| -> Result {
        // The host reads the favourites again once its read is 30 seconds
        // old, when the list is next shown.
        let deadline = Instant::now() + Duration::from_secs(120);
        let mut attempt = 0;
        let on = loop {
            attempt += 1;
            let before = phoenix.log().matches(RAISED).count();
            let shown = emoji_list(window, captures, &format!("fav-emoji-on-{attempt}"), FAVOURITE_QUERY);
            thread::sleep(Duration::from_millis(500));
            let raised = phoenix.log().matches(RAISED).count() > before;
            if !message_box_empty(window, captures, &format!("fav-emoji-on-{attempt}-cleared"))? {
                return Err("the message box did not clear".into());
            }
            if raised {
                break shown?;
            }
            if Instant::now() > deadline {
                return Err(format!("the favourite was never put first for :{FAVOURITE_QUERY}"));
            }
            thread::sleep(Duration::from_secs(10));
        };
        switch_off(phoenix, captures, "protonncord.fav-emoji-first", "emoji autocomplete keeps Phoenix's own order again")?;
        let off = emoji_list(window, captures, "fav-emoji-off", FAVOURITE_QUERY)?;
        if !message_box_empty(window, captures, "fav-emoji-off-cleared")? {
            return Err("the message box did not clear".into());
        }
        println!(":{FAVOURITE_QUERY} with the plugin: {on:?}");
        println!(":{FAVOURITE_QUERY} without it: {off:?}");
        if !on.first().is_some_and(|first| first.contains(FAVOURITE)) {
            return Err(format!("with the plugin, the list does not start with {FAVOURITE}"));
        }
        if off.first().is_some_and(|first| first.contains(FAVOURITE)) {
            return Err(format!("without the plugin, the list starts with {FAVOURITE} too"));
        }
        Ok(())
    })();
    if made {
        let taken = favourite_from_the_picker(window, captures, "fav-emoji-remove", "Unfavourite Emoji")
            .and_then(|offered| match squeezed(&offered) == squeezed("Unfavourite Emoji") {
                true => Ok(()),
                false => Err(format!("the menu offered {offered:?} when the favourite was to be taken back")),
            })
            // Looked at once more, clicking nothing.
            .and_then(|()| favourite_from_the_picker(window, captures, "fav-emoji-after", ""))
            .and_then(|offered| match squeezed(&offered) == squeezed("Favourite Emoji") {
                true => Ok(println!("{FAVOURITE} is no favourite again.")),
                false => Err(format!("the menu still offers {offered:?} after the favourite was taken back")),
            });
        if let Err(why) = taken {
            return Err(format!("{}; and the favourite could not be taken back: {why}", checked.err().unwrap_or_default()));
        }
    }
    checked
}

/// Picks the Save As dialog's file name for a file the plugin is saving,
/// types a path in the captures, saves, and returns what was saved. The
/// dialog must suggest a name starting with `suggested`.
fn save_into_the_captures(phoenix: &Phoenix, captures: &Path, name: &str, suggested: &str, file: &str) -> Result<Vec<u8>> {
    let (dialog, _) = plugin_window(phoenix, captures, "Save As", &format!("{name}-dialog"))?;
    let Some(name_box) = screen::file_name_box(dialog) else {
        screen::press_button(dialog, "Cancel");
        return Err(format!("the Save As dialog has no file name box; see {name}-dialog.bmp"));
    };
    let shown = screen::text_of(name_box);
    if !shown.starts_with(suggested) {
        screen::press_button(dialog, "Cancel");
        return Err(format!("the dialog suggests {shown:?}, not {suggested}..."));
    }
    // Typed, as in the export check, so nothing lands in a folder of the
    // user's.
    let path = captures.join(file);
    let typed = path.display().to_string();
    screen::clear_text(name_box);
    screen::type_text(name_box, &typed);
    thread::sleep(Duration::from_secs(1));
    if screen::text_of(name_box) != typed {
        screen::press_button(dialog, "Cancel");
        return Err("the file name did not take; cancelled".into());
    }
    screen::press_enter(name_box);
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        // Written whole: a ZIP archive ends with its directory.
        match std::fs::read(&path) {
            Ok(bytes) if protonncord_plugin_kit::zip::list(&bytes).is_some() => return Ok(bytes),
            _ if Instant::now() < deadline => thread::sleep(Duration::from_millis(250)),
            _ => {
                if let Some(dialog) = screen::find_titled(phoenix.pid, "Save As") {
                    screen::press_button(dialog, "Cancel");
                }
                return Err(format!("no whole archive was saved at {}", path.display()));
            }
        }
    }
}

/// Opens SaveFavoriteGIFs' page, presses Save All, saves the archive in
/// the captures and checks it holds as many GIFs as the plugin saved,
/// with the list of links.
fn save_the_favourite_gifs(phoenix: &Phoenix, captures: &Path) -> Result {
    let window = screen::find_window(phoenix.pid).ok_or("Phoenix has no window")?;
    let lines = crate::e2e::plugin_page(phoenix, window, captures, "SaveFavoriteGIFs", |text| text == "Favourite GIFs", "save-gifs-page")?;
    let button = lines.iter().find(|line| squeezed(&line.text) == "saveall").ok_or("the page has no Save All; see save-gifs-page.bmp")?;
    let (x, y) = button.center();
    screen::click(window, x, y);
    phoenix.wait_for_log("downloading your favourite GIFs", 1, Duration::from_secs(10))?;
    let log = || phoenix.log();
    let deadline = Instant::now() + Duration::from_secs(120);
    while screen::find_titled(phoenix.pid, "Save As").is_none() {
        if log().contains("you have no favourite GIFs to save") {
            return Err("the account has no favourite GIFs to save".into());
        }
        if Instant::now() > deadline {
            return Err("no Save As dialog opened".into());
        }
        thread::sleep(Duration::from_millis(500));
    }
    let bytes = save_into_the_captures(phoenix, captures, "save-gifs", "favorite-gifs", "favorite-gifs.zip")?;
    phoenix.wait_for_log(" favourite GIFs", 2, Duration::from_secs(10))?;
    let entries = protonncord_plugin_kit::zip::list(&bytes).unwrap_or_default();
    // "saved all N favourite GIFs" or "saved N of M favourite GIFs; ..."
    let log = log();
    let line = log.lines().rev().find(|line| line.contains(" favourite GIFs") && line.contains("] saved ")).unwrap_or_default();
    let saved = line
        .split_once("] saved ")
        .map(|(_, rest)| rest.trim_start_matches("all "))
        .and_then(|rest| rest.split(' ').next()?.parse::<usize>().ok())
        .ok_or_else(|| format!("cannot read how many were saved from {line:?}"))?;
    let links = entries.iter().find(|entry| entry.name == "favorites.txt").ok_or("the archive has no favorites.txt")?;
    if entries.len() != saved + 1 {
        return Err(format!("the archive holds {} files, not the {saved} GIFs saved and the list", entries.len()));
    }
    println!("Saved {saved} favourite GIFs, {} bytes in all, with a list of {} bytes.", bytes.len(), links.size);
    Ok(())
}

/// Goes down the server list, reading each icon's tooltip, and on each
/// server's menu (never a folder's) clicks Download Emojis and Stickers
/// until one has emojis or stickers of its own. Nothing is opened: a menu
/// that is not a server's is closed again. The archive is saved in the
/// captures and must hold what the plugin says it saved.
fn save_a_servers_emojis(phoenix: &Phoenix, captures: &Path) -> Result {
    // Only the server menu reads this.
    const CONFIRM: &str = "Hide Muted Channels";
    const NONE: &str = "has no emojis or stickers of its own";
    screen::send_to_back(screen::wait_for_window(phoenix.pid, Duration::from_secs(45))?);
    thread::sleep(Duration::from_secs(20));
    let window = screen::wait_for_window(phoenix.pid, Duration::from_secs(30))?;
    screen::send_to_back(window);
    // Phoenix opens where it was left, which may be a server.
    crate::live::show_the_dm_list(window);
    let home = screen::capture(window)?;
    home.save(&captures.join("dumper-home.bmp"));
    let before = screen::read_text(&home)?;
    let search = before
        .iter()
        .find(|line| line.text.contains("Find or start"))
        .ok_or("the DM list is not showing; the server list cannot be found")?;
    let rail = (search.x - 60).max(20) / 2;
    // Below the line under Direct Messages and its unread DMs.
    let separator = crate::live::servers_start(&home, rail, search.y - 60, search.y + 400)
        .ok_or("the line above the servers in the server list was not found")?;
    let (mut y, mut last, mut tried) = (separator + 28, String::new(), 0);
    while y < home.height - 120 && tried < 12 {
        screen::hover(window, rail, y);
        thread::sleep(Duration::from_millis(600));
        let lines = screen::read_text(&screen::capture(window)?)?;
        let tip = lines
            .iter()
            .filter(|line| line.x > rail + 20 && line.x < home.width / 2 && (line.center().1 - y).abs() < 24)
            .filter(|line| !before.iter().any(|old| old.text == line.text && (old.y - line.y).abs() < 4))
            .map(|line| line.text.as_str())
            .collect::<Vec<_>>()
            .join(" ");
        // A folder's tooltip lists its servers, separated by commas.
        if tip.is_empty() || tip == last || tip.contains(", ") {
            y += 24;
            continue;
        }
        last = tip;
        tried += 1;
        let name = format!("dumper-{tried}");
        let empty = phoenix.log().matches(NONE).count();
        if let Err(why) = click_in_menu(window, captures, &name, (rail, y), Some(CONFIRM), "Download Emojis and Stickers") {
            println!("server {tried}: {why}");
            y += 24;
            continue;
        }
        let deadline = Instant::now() + Duration::from_secs(60);
        loop {
            if screen::find_titled(phoenix.pid, "Save As").is_some() {
                return check_the_saved_server(phoenix, captures, tried);
            }
            if phoenix.log().matches(NONE).count() > empty {
                println!("server {tried} has no emojis or stickers of its own");
                break;
            }
            if Instant::now() > deadline {
                return Err(format!("server {tried}: no Save As dialog opened"));
            }
            thread::sleep(Duration::from_millis(500));
        }
        y += 24;
    }
    Err(format!("none of the first {tried} servers has emojis or stickers of its own"))
}

/// Saves the server's archive from the open dialog and checks it.
fn check_the_saved_server(phoenix: &Phoenix, captures: &Path, server: usize) -> Result {
    let bytes = save_into_the_captures(phoenix, captures, "dumper", "server-", "server-emojis.zip")?;
    phoenix.wait_for_log("of a server's emojis and", 1, Duration::from_secs(10))?;
    let entries = protonncord_plugin_kit::zip::list(&bytes).unwrap_or_default();
    let log = phoenix.log();
    let line = log.lines().rev().find(|line| line.contains("of a server's emojis and")).unwrap_or_default();
    let numbers: Vec<usize> = line.split(' ').filter_map(|word| word.parse().ok()).collect();
    let [.., emojis, stickers] = numbers[..] else {
        return Err(format!("cannot read the counts in {line:?}"));
    };
    let count = |folder: &str| entries.iter().filter(|entry| entry.name.starts_with(folder)).count();
    if (count("emojis/"), count("stickers/")) != (emojis, stickers) {
        return Err(format!("the archive holds {} emojis and {} stickers, not {emojis} and {stickers}", count("emojis/"), count("stickers/")));
    }
    let images = entries.iter().filter(|entry| entry.size > 0).count();
    if images != entries.len() {
        return Err(format!("{} of the {} files saved are empty", entries.len() - images, entries.len()));
    }
    println!("Saved {emojis} emojis and {stickers} stickers of server {server}, {} bytes in all.", bytes.len());
    Ok(())
}

/// Opens the @Protonn DM, stops Phoenix and starts it again in the same
/// home: the DM is open again without a click.
fn reopen_the_test_dm(phoenix: &Phoenix, captures: &Path) -> Result {
    open_the_test_dm(phoenix, captures, "keep-first")?;
    // The plugin is told of the DM on a thread of its own, and names it.
    let start = phoenix.home.join("data").join("protoncord-host").join("start-channel.txt");
    let named = Instant::now() + Duration::from_secs(20);
    while !std::fs::read_to_string(&start).is_ok_and(|text| text.starts_with("protonncord.keep-current-channel ")) {
        if Instant::now() > named {
            return Err("the plugin never named a channel to start in".into());
        }
        thread::sleep(Duration::from_millis(250));
    }
    crate::phoenix::stop(phoenix.pid);
    thread::sleep(Duration::from_secs(3));
    let again = Phoenix::launch(&phoenix.home, &[])?;
    println!("Started Phoenix again, PID {}", again.pid);
    let mut window = screen::wait_for_window(again.pid, Duration::from_secs(45))?;
    screen::send_to_back(window);
    // Nothing is clicked or typed: Phoenix opens the DM once it has signed in.
    let placeholder = format!("message@{}", crate::live::CONVERSATION.to_lowercase());
    let deadline = Instant::now() + Duration::from_secs(90);
    loop {
        thread::sleep(Duration::from_secs(3));
        window = screen::wait_for_window(again.pid, Duration::from_secs(30))?;
        let capture = screen::capture(window)?;
        let lines = screen::read_text(&capture)?;
        if lines.iter().any(|line| line.text.to_lowercase().split_whitespace().collect::<String>().contains(&placeholder)) {
            capture.save(&captures.join("keep-reopened.bmp"));
            println!("Phoenix started in @{}", crate::live::CONVERSATION);
            return Ok(());
        }
        if Instant::now() > deadline {
            capture.save(&captures.join("keep-reopened.bmp"));
            return Err(format!("Phoenix started without @{} open", crate::live::CONVERSATION));
        }
    }
}

/// Opens the @Protonn DM and types in its message box without sending,
/// then clears what it typed.
fn type_in_the_test_dm(phoenix: &Phoenix, captures: &Path) -> Result {
    let window = open_the_test_dm(phoenix, captures, "typing")?;
    screen::type_text(window, "typing check");
    thread::sleep(Duration::from_secs(3));
    screen::capture(window)?.save(&captures.join("typing-typed.bmp"));
    if !message_box_empty(window, captures, "typing-after")? {
        return Err("what was typed is still in the message box".into());
    }
    Ok(())
}

/// Opens the @Protonn DM in the window, with its message box empty.
fn open_the_test_dm(phoenix: &Phoenix, captures: &Path, name: &str) -> Result<HWND> {
    let (window, _) = crate::live::open_conversation(phoenix, captures, name)?;
    // Opening a conversation focuses its message box; a draft left there
    // would hide the placeholder.
    if !message_box_empty(window, captures, &format!("{name}-cleared"))? {
        return Err(format!("the open conversation is not @{}; nothing was typed", crate::live::CONVERSATION));
    }
    Ok(window)
}

/// Clears the focused message box and says whether it shows its
/// placeholder for @Protonn.
fn message_box_empty(window: HWND, captures: &Path, name: &str) -> Result<bool> {
    // The caret before the placeholder can run into it when read.
    let placeholder = format!("message@{}", crate::live::CONVERSATION.to_lowercase());
    let shows_placeholder = |line: &screen::Line| {
        line.text.to_lowercase().split_whitespace().collect::<String>().contains(&placeholder)
    };
    screen::press_backspace(window, 200);
    thread::sleep(Duration::from_secs(2));
    let capture = screen::capture(window)?;
    capture.save(&captures.join(format!("{name}.bmp")));
    let lines = screen::read_text(&capture)?;
    if !lines.iter().any(shows_placeholder) {
        let foot: Vec<&str> =
            lines.iter().filter(|line| line.y > capture.height * 3 / 4).map(|line| line.text.as_str()).collect();
        println!("{name}: the foot of the window reads {foot:?}");
        return Ok(false);
    }
    Ok(true)
}

/// `plugin-check <folder>`: installs that plugin alone, approved and
/// switched on, in a separate Phoenix and waits for what its check expects.
pub fn plugin_check(folder: &str) -> Result {
    let check = CHECKS
        .iter()
        .find(|check| check.folder == folder)
        .ok_or_else(|| format!("no check for {folder}; known: {}", names()))?;
    files::build()?;
    let home = files::test_home(&format!("plugin-{}", folder.replace(':', "-")))?;
    let plugin_folder = folder.split(':').next().unwrap_or(folder);
    // A bundled plugin, or else one of the tests' fixtures.
    let mut source = files::root().join("native").join("plugins").join(plugin_folder);
    if !source.is_dir() {
        source = files::root().join("xtask").join("fixtures").join(plugin_folder);
    }
    let plugin = crate::install::install_plugin(&source, &home.join("plugins"))?;
    protoncord_sandbox::grants::approve_manifest(&home.join("data"), &plugin)?;
    set_enabled(&plugin, true)?;
    seed_options(plugin_folder, &home)?;
    if let Some((_, prepare)) = PREPARE.iter().find(|(known, _)| *known == folder) {
        prepare(&home)?;
    }
    let phoenix = Phoenix::launch(&home, check.environment)?;
    println!("Started Phoenix PID {}", phoenix.pid);
    if let Some(action) = check.action {
        let started = Instant::now() + STARTUP;
        while !phoenix.log().contains(check.lines[0]) {
            if Instant::now() > started {
                return Err(format!("{folder}: never became active
{}", phoenix.log()));
            }
            thread::sleep(Duration::from_millis(250));
        }
        let captures = home.join("captures");
        std::fs::create_dir_all(&captures).map_err(|error| error.to_string())?;
        action(&phoenix, &captures)?;
        println!("Captures: {}", captures.display());
    }
    let deadline = Instant::now() + STARTUP + check.within;
    let mut missing: Vec<&str> = check.lines.to_vec();
    while !missing.is_empty() {
        let log = phoenix.log();
        missing.retain(|line| !log.contains(line));
        if Instant::now() > deadline {
            return Err(format!("{folder}: the log never showed {missing:?}\n{log}"));
        }
        thread::sleep(Duration::from_millis(250));
    }
    let log = phoenix.log();
    let errors: Vec<&str> = log
        .lines()
        .filter(|line| line.contains("ERROR") && (line.contains(plugin_folder) || line.contains("panicked")))
        .collect();
    if !errors.is_empty() {
        return Err(format!("{folder}: errors in the log:\n{}", errors.join("\n")));
    }
    println!("{folder}: every expected line appeared.");
    Ok(())
}

fn names() -> String {
    CHECKS.iter().map(|check| check.folder).collect::<Vec<_>>().join(", ")
}

/// Theme colours for @Protonn's profile, which has none, given to it with
/// `PROTONCORD_PROBE_PROFILE`: red over blue. Phoenix draws them only on a
/// Nitro profile.
const RED_THEME: &str = r#"{"premium_type":2,"user_profile":{"theme_colors":[12591136,2113728]}}"#;

/// A bio for @Protonn's profile with `RED_THEME`'s colours hidden in it as
/// 3y3 text, given to it with `PROTONCORD_PROBE_PROFILE`.
const HIDDEN_RED_THEME: &str =
    "{\"user_profile\":{\"bio\":\"FakeProfileThemes check \u{E005B}\u{E0023}\u{E0063}\u{E0030}\u{E0032}\u{E0030}\u{E0032}\u{E0030}\u{E002C}\u{E0023}\u{E0032}\u{E0030}\u{E0034}\u{E0030}\u{E0063}\u{E0030}\u{E005D}\"}}";

/// Opens @Protonn's full profile from the name at the top of the test DM,
/// saves it as `name` and closes it again. Returns the capture and the
/// "Member Since" heading in its card, or the "Friends Since" one under
/// it when OCR misses the first.
fn show_the_profile(window: HWND, captures: &Path, name: &str) -> Result<(screen::Capture, screen::Line)> {
    let lines = shown(window, captures, &format!("{name}-dm"))?;
    // The name in the conversation's header bar, left of its buttons.
    let header = lines
        .iter()
        .filter(|line| line.text.starts_with(crate::live::CONVERSATION) && line.x > 150 && line.y < 160)
        .min_by_key(|line| line.y)
        .ok_or("the conversation's name is not at the top of the window")?;
    let (x, y) = header.center();
    // A click while Phoenix is still settling may only show the name's
    // tooltip.
    let mut read = Vec::new();
    for _ in 0..3 {
        screen::click(window, x, y);
        thread::sleep(Duration::from_secs(4));
        // Away from the header, whose name shows a tooltip while the
        // pointer is on it.
        screen::hover(window, 20, 20);
        thread::sleep(Duration::from_secs(1));
        let capture = screen::capture(window)?;
        capture.save(&captures.join(format!("{name}.bmp")));
        // Its small headings on a theme's colours are missed now and then in
        // the whole window: the profile, in its middle, is read enlarged too.
        let (width, height) = (capture.width, capture.height);
        let mut lines = screen::read_text(&capture)?;
        lines.extend(screen::read_text_in(&capture, (width / 4, 0, width * 3 / 4, height), 2)?);
        screen::press_escape(window);
        thread::sleep(Duration::from_secs(1));
        // The heading alone, which OCR may misread on a theme's colours
        // ("Memtkr Since"); a connection reads "Member since" and a date,
        // and "Friends Since" comes after it.
        // Its M may be read as a quote mark ("\"em tkr Since").
        let heading = |line: &&screen::Line| {
            let text = squeezed(&line.text);
            let text = text.trim_start_matches(|c: char| !c.is_alphanumeric());
            !text.starts_with("fr") && text.ends_with("since") && (6..=12).contains(&text.len())
        };
        // The conversation's own profile panel, at the window's right edge,
        // has the heading too when it is open, dimmed behind the profile.
        let in_front = |line: &&screen::Line| line.x < capture.width * 3 / 4;
        if let Some(since) = lines.iter().filter(in_front).filter(heading).min_by_key(|line| line.y) {
            return Ok((capture, since.clone()));
        }
        // On a red theme OCR can miss "Member Since" altogether. "Friends
        // Since", the next heading down, then places the card: a row of
        // text lower, the band above it is still the card.
        let friends = |line: &&screen::Line| squeezed(&line.text).trim_start_matches(|c: char| !c.is_alphanumeric()) == "friendssince";
        if let Some(since) = lines.iter().filter(in_front).filter(friends).min_by_key(|line| line.y) {
            return Ok((capture, since.clone()));
        }
        read = lines.into_iter().map(|line| line.text).collect();
    }
    Err(format!("@{}'s profile did not open, or its card reads no Since heading; the window reads {read:?}", crate::live::CONVERSATION))
}

/// The share of the profile card above `since` (its "Member Since"
/// heading) whose colour passes `test`.
fn card_share(capture: &screen::Capture, since: &screen::Line, test: impl Fn([u8; 3]) -> bool) -> f64 {
    let (mut passed, mut all) = (0u32, 0u32);
    for y in (since.y - 450).max(0)..since.y.min(capture.height) {
        for x in (since.x - 20).max(0)..(since.x + 340).min(capture.width) {
            if (x + y) % 3 != 0 {
                continue;
            }
            all += 1;
            passed += u32::from(test(capture.pixel(x, y)));
        }
    }
    f64::from(passed) / f64::from(all.max(1))
}

/// The red of `RED_THEME`.
fn theme_red([r, g, b]: [u8; 3]) -> bool {
    r > 150 && g < 80 && b < 90
}

/// The light card Phoenix draws for a Nitro profile without colours.
fn light([r, g, b]: [u8; 3]) -> bool {
    r > 150 && g > 150 && b > 150
}

/// NoProfileThemes: @Protonn's profile, given red theme colours by the
/// probe, is opened and shown without them.
fn open_the_profile(phoenix: &Phoenix, captures: &Path) -> Result {
    let window = open_the_test_dm(phoenix, captures, "no-profile-themes")?;
    let (capture, since) = show_the_profile(window, captures, "no-profile-themes-profile")?;
    let red = card_share(&capture, &since, theme_red);
    let light = card_share(&capture, &since, light);
    println!("NoProfileThemes: the profile card is {:.1}% the theme's red and {:.1}% light.", red * 100.0, light * 100.0);
    // A card drawn with the theme is about 15% red; one drawn with the theme
    // Phoenix makes from the avatar is mostly light.
    if red > 0.03 || light > 0.3 {
        return Err("the profile is still themed".into());
    }
    Ok(())
}

/// FakeProfileThemes: @Protonn's profile, whose bio the probe gives hidden
/// red and blue colours, is opened and shown with them as its theme.
fn open_a_hidden_theme(phoenix: &Phoenix, captures: &Path) -> Result {
    let window = open_the_test_dm(phoenix, captures, "fake-profile-themes")?;
    let (capture, since) = show_the_profile(window, captures, "fake-profile-themes-profile")?;
    let red = card_share(&capture, &since, theme_red);
    println!("FakeProfileThemes: {:.1}% of the profile card is the hidden theme's red.", red * 100.0);
    // A card drawn without a theme is under 1% red.
    if red < 0.05 {
        return Err("the profile is not drawn with the hidden colours".into());
    }
    // Copy on the plugin's page copies the default colours, hidden.
    let row = |text: &str| text == "Colours for your bio";
    let lines = crate::e2e::plugin_page(phoenix, window, captures, "FakeProfileThemes", row, "fake-profile-themes-page")?;
    let title = lines.iter().find(|line| row(&line.text)).ok_or("the page has no row for your bio")?;
    let copy = lines
        .iter()
        .filter(|line| line.text == "Copy" && (line.center().1 - title.center().1).abs() < 30)
        .max_by_key(|line| line.x)
        .ok_or("the row for your bio has no Copy button; see fake-profile-themes-page.bmp")?;
    // The user's clipboard is put back after; emptied, a copy of the same
    // text as before still shows.
    let _saved = crate::clipboard::Saved::take();
    crate::clipboard::empty();
    let before = crate::clipboard::text();
    let (x, y) = copy.center();
    screen::click(window, x, y);
    let text = copied(&before)?;
    screen::press_escape(window);
    let hidden: String = std::iter::once(' ')
        .chain("[#5865f2,#eb459e]".chars().filter_map(|c| char::from_u32(0xe0000 + c as u32)))
        .collect();
    if text != hidden {
        return Err(format!("Copy copied {} characters that are not the default colours", text.chars().count()));
    }
    println!("FakeProfileThemes: Copy copied the default colours as {} characters, all but the first invisible.", text.chars().count());
    Ok(())
}

/// CopyProfileColors: once @Protonn's profile, given red and blue theme
/// colours by the probe, has been opened, Copy Profile Colors on their row
/// in the DM list copies the two colours.
fn copy_profile_colours(phoenix: &Phoenix, captures: &Path) -> Result {
    let window = open_the_test_dm(phoenix, captures, "profile-colors")?;
    show_the_profile(window, captures, "profile-colors-profile")?;
    let _saved = crate::clipboard::Saved::take();
    crate::clipboard::empty();
    let before = crate::clipboard::text();
    let mute = format!("Mute @{}", crate::live::CONVERSATION);
    let on = MenuOn { window, row: crate::live::CONVERSATION, confirm: Some(&mute) };
    click_in_menu(window, captures, "profile-colors", on.at()?, on.confirm, "Copy Profile Colors")?;
    let text = copied(&before)?;
    // RED_THEME's colours.
    if text != "#c02020,#2040c0" {
        return Err(format!("Copy Profile Colors copied \"{text}\", not the profile's colours"));
    }
    println!("CopyProfileColors copied {text}.");
    Ok(())
}

/// A banner for @Protonn's profile, which has none, given to it with
/// `PROTONCORD_PROBE_PROFILE`. Phoenix finds no such image and draws none.
const PROBE_BANNER: &str = r#"{"user_profile":{"banner":"probebanner"}}"#;

/// CopyUserMediaUrls: on @Protonn's row in the DM list, Copy Avatar URL
/// copies the link to the avatar of the user Copy User ID gives, and, once
/// their profile was opened, Copy Banner URL the link to the banner the
/// probe gave it.
fn copy_user_media_urls(phoenix: &Phoenix, captures: &Path) -> Result {
    let window = open_the_test_dm(phoenix, captures, "media-urls")?;
    show_the_profile(window, captures, "media-urls-profile")?;
    let _saved = crate::clipboard::Saved::take();
    let mute = format!("Mute @{}", crate::live::CONVERSATION);
    let on = MenuOn { window, row: crate::live::CONVERSATION, confirm: Some(&mute) };
    let (id, avatar) = copy_twice_from_a_menu(&on, captures, "media-urls-avatar", "Copy User ID", "Copy Avatar URL")?;
    let own = format!("https://cdn.discordapp.com/avatars/{id}/");
    let default = avatar.starts_with("https://cdn.discordapp.com/embed/avatars/") && avatar.ends_with(".png");
    if !(avatar.starts_with(&own) && avatar.ends_with("?size=4096") || default) {
        return Err("Copy Avatar URL did not copy an avatar of the user Copy User ID gives".into());
    }
    println!("Copy Avatar URL copied {} of the user Copy User ID gives.", if default { "the default avatar" } else { "the avatar" });
    click_in_menu(window, captures, "media-urls-banner", on.at()?, on.confirm, "Copy Banner URL")?;
    let banner = copied(&Some(avatar))?;
    if banner != format!("https://cdn.discordapp.com/banners/{id}/probebanner.png?size=4096") {
        return Err("Copy Banner URL did not copy the banner the probe gave the profile".into());
    }
    println!("Copy Banner URL copied the banner the probe gave the profile.");
    Ok(())
}

/// Two activities the probe gives Phoenix's presence: a game and music.
const PROBE_TWO: &str = r#"[{"name":"Probe Game","type":0},{"name":"Probe Tune","type":2}]"#;

/// IgnoreActivities, started hiding "Probe Game" by name: Phoenix sends
/// the probe's music without the game, and the page lists both. Once their
/// switches hide the music instead, Phoenix sends the game without it.
fn ignore_an_activity(phoenix: &Phoenix, captures: &Path) -> Result {
    let window = screen::wait_for_window(phoenix.pid, Duration::from_secs(45))?;
    screen::send_to_back(window);
    let alone = |shown: &str| shown.contains("2:Probe Tune") && !shown.contains("Probe Game");
    let shown = presence_sent(phoenix, 0, alone, "the music alone")?;
    println!("IgnoreActivities, hiding Probe Game: Phoenix sent {shown}");
    let lines =
        crate::e2e::plugin_page(phoenix, window, captures, "IgnoreActivities", |text| text == "Probe Tune", "ignore-activities-page")?;
    if !lines.iter().any(|line| line.text == "Probe Game") {
        return Err("the page does not list the hidden game; see ignore-activities-page.bmp".into());
    }
    let after = sent_count(phoenix);
    crate::e2e::toggle_row(phoenix, window, captures, "Probe Tune", "ignore-activities-tune")?;
    presence_sent(phoenix, after, |shown| !shown.contains("Probe"), "neither of them")?;
    let after = sent_count(phoenix);
    crate::e2e::toggle_row(phoenix, window, captures, "Probe Game", "ignore-activities-game")?;
    let alone = |shown: &str| shown.contains("0:Probe Game") && !shown.contains("Probe Tune");
    let shown = presence_sent(phoenix, after, alone, "the game alone")?;
    println!("IgnoreActivities, hiding Probe Tune: Phoenix sent {shown}");
    end_the_probe(phoenix, captures, "protonncord.ignore-activities", "Probe")
}

/// Reads the open settings page, saved as `name`, and clicks the button
/// labelled `label` on the row whose title `row` accepts.
fn press_on_page(window: HWND, captures: &Path, name: &str, row: impl Fn(&str) -> bool, label: &str) -> Result {
    let capture = screen::capture(window)?;
    capture.save(&captures.join(format!("{name}.bmp")));
    let lines = screen::read_text(&capture)?;
    let title = lines.iter().find(|line| row(&line.text)).ok_or_else(|| format!("the page has no such row; see {name}.bmp"))?;
    let button = lines
        .iter()
        .filter(|line| line.text == label && (line.center().1 - title.center().1).abs() < 30)
        .max_by_key(|line| line.x)
        .ok_or_else(|| format!("the row has no {label} button; see {name}.bmp"))?;
    let (x, y) = button.center();
    screen::click(window, x, y);
    Ok(())
}

/// FriendCodes: when the account has no friend codes, the page makes one,
/// copies its link and revokes them all again, which is that one; codes
/// the account has of its own are left alone.
fn make_copy_and_revoke_a_friend_code(phoenix: &Phoenix, captures: &Path) -> Result {
    const NONE: &str = "listed your friend codes: 0";
    let window = screen::wait_for_window(phoenix.pid, Duration::from_secs(45))?;
    phoenix.wait_for_log("listed your friend codes", 1, Duration::from_secs(120))?;
    let make = |text: &str| text == "Make a friend code";
    let lines = crate::e2e::plugin_page(phoenix, window, captures, "FriendCodes", make, "friend-codes-page")?;
    if !phoenix.log().contains(NONE) {
        println!("The account has friend codes of its own, so none was made or revoked.");
        return Ok(());
    }
    if !lines.iter().any(|line| line.text == "No friend codes") {
        return Err("the page does not say there are no codes; see friend-codes-page.bmp".into());
    }
    press_on_page(window, captures, "friend-codes-before", make, "Make")?;
    phoenix.wait_for_log("made a friend code", 1, Duration::from_secs(15))?;
    phoenix.wait_for_log("listed your friend codes: 1", 1, Duration::from_secs(15))?;
    thread::sleep(Duration::from_secs(2));
    let _saved = crate::clipboard::Saved::take();
    crate::clipboard::empty();
    let before = crate::clipboard::text();
    press_on_page(window, captures, "friend-codes-made", |text| text.starts_with("discord.gg/"), "Copy")?;
    let link = copied(&before)?;
    if !link.starts_with("https://discord.gg/") || link.len() <= "https://discord.gg/".len() {
        return Err("Copy did not copy a friend code's link".into());
    }
    phoenix.wait_for_log("copied a friend code", 1, Duration::from_secs(5))?;
    println!("FriendCodes made a code and copied its link.");
    press_on_page(window, captures, "friend-codes-copied", |text| text == "Revoke all", "Revoke")?;
    phoenix.wait_for_log("revoked your friend codes", 1, Duration::from_secs(15))?;
    phoenix.wait_for_log(NONE, 2, Duration::from_secs(15))?;
    thread::sleep(Duration::from_secs(2));
    screen::capture(window)?.save(&captures.join("friend-codes-revoked.bmp"));
    screen::press_escape(window);
    println!("FriendCodes revoked the code it made; the account has none again.");
    Ok(())
}

/// ViewIcons: View Avatar on @Protonn's row in the DM list shows their
/// avatar in a window whose Copy link copies its full-size link, and View
/// Icon on the test server's menu shows its icon, or says it has none.
fn view_an_avatar_and_an_icon(phoenix: &Phoenix, captures: &Path) -> Result {
    let window = open_the_test_dm(phoenix, captures, "view-icons")?;
    let _saved = crate::clipboard::Saved::take();
    let mute = format!("Mute @{}", crate::live::CONVERSATION);
    let on = MenuOn { window, row: crate::live::CONVERSATION, confirm: Some(&mute) };
    let before = crate::clipboard::text();
    click_in_menu(window, captures, "view-icons-id", on.at()?, on.confirm, "Copy User ID")?;
    let id = copied(&before)?;
    click_in_menu(window, captures, "view-icons-avatar", on.at()?, on.confirm, "View Avatar")?;
    phoenix.wait_for_log("showing an image: avatar", 1, Duration::from_secs(20))?;
    let (shown, _) = plugin_window(phoenix, captures, "Avatar", "view-icons-avatar-window")?;
    let capture = screen::capture(shown)?;
    // The image fills the window below its text: count what is not the
    // window's own plain background there.
    let drawn = pixels_where(&capture, (10, capture.height / 4, capture.width - 10, capture.height * 3 / 4), |[r, g, b]| {
        let (high, low) = (r.max(g).max(b), r.min(g).min(b));
        high - low > 30
    });
    println!("ViewIcons: {drawn} coloured pixels in the avatar's window.");
    if drawn < 500 {
        return Err("the avatar's window shows no image; see view-icons-avatar-window.bmp".into());
    }
    press(phoenix, shown, "Avatar", "Copy Link")?;
    let link = copied(&Some(id.clone()))?;
    let own = link.starts_with(&format!("https://cdn.discordapp.com/avatars/{id}/")) && link.contains("?size=4096");
    if !own && !link.starts_with("https://cdn.discordapp.com/embed/avatars/") {
        return Err("Copy Link did not copy the avatar of the user Copy User ID gives".into());
    }
    println!("ViewIcons: Copy Link copied the full-size avatar of the user Copy User ID gives.");
    let (window, header) = open_the_test_server(phoenix, captures, "view-icons-server")?;
    click_in_menu(window, captures, "view-icons-icon", header, Some("Hide Muted Channels"), "View Icon")?;
    let deadline = Instant::now() + Duration::from_secs(20);
    loop {
        let log = phoenix.log();
        if log.contains("showing an image: server icon") {
            let (shown, _) = plugin_window(phoenix, captures, "Server icon", "view-icons-icon-window")?;
            shut(phoenix, shown, "Server icon")?;
            println!("ViewIcons: View Icon showed {TEST_SERVER}'s icon.");
            break;
        }
        if log.contains("had no image to show") {
            let (shown, lines) = plugin_window(phoenix, captures, "Server icon", "view-icons-icon-window")?;
            shut(phoenix, shown, "Server icon")?;
            let text: Vec<&str> = lines.iter().map(|line| line.text.as_str()).collect();
            println!("ViewIcons: {TEST_SERVER} has no icon; the window reads {text:?}");
            break;
        }
        if Instant::now() > deadline {
            return Err("View Icon showed nothing".into());
        }
        thread::sleep(Duration::from_millis(250));
    }
    Ok(())
}

/// A GitHub account for @Protonn's profile, given to it with
/// `PROTONCORD_PROBE_PROFILE`: the one this repository belongs to.
const PROBE_GITHUB: &str = r#"{"connected_accounts":[{"type":"github","id":"72932384","name":"ProtonDev-sys","verified":true}]}"#;

/// GithubRepos: @Protonn's profile, given a GitHub account by the probe,
/// shows its repositories under the bio. GitHub may answer after the
/// profile is drawn the first time; it is opened again then.
fn show_github_repositories(phoenix: &Phoenix, captures: &Path) -> Result {
    let window = open_the_test_dm(phoenix, captures, "github-repos")?;
    let mut read = Vec::new();
    for attempt in 1..=3 {
        let name = format!("github-repos-profile-{attempt}");
        let (capture, _) = show_the_profile(window, captures, &name)?;
        let lines = screen::read_text(&capture)?;
        if let Some(line) = lines.iter().find(|line| squeezed(&line.text).starts_with("github")) {
            println!("GithubRepos: the profile reads \"{}\" under its bio ({name}.bmp).", line.text);
            return Ok(());
        }
        read = lines.into_iter().map(|line| line.text).collect();
        thread::sleep(Duration::from_secs(3));
    }
    Err(format!("the profile shows no GitHub line; it reads {read:?}"))
}

/// CleanChannelName: the test server's channel list (read only) shows the
/// names the plugin logged as they are, where Phoenix's own have emoji.
/// Keep Original Name on one of those channels' menu brings its own name
/// back, and again cleans it. Switched off, the list goes back to Phoenix's
/// names.
fn clean_the_channel_list(phoenix: &Phoenix, captures: &Path) -> Result {
    const NAME: &str = "clean-channel-name";
    const KEPT: &str = "changed the channels left as they are";
    let (window, _) = crate::live::open_server_channel(phoenix, captures, NAME)?;
    let cleaned = quoted_after(&phoenix.log(), "showing a channel as ");
    if cleaned.is_empty() {
        return Err("the plugin cleaned no channel name in the test server's list".into());
    }
    // The cleaned names the channel list, left of chat, shows as they are,
    // and where.
    let listed = |name: &str| -> Result<Vec<(String, (i32, i32))>> {
        let capture = screen::capture(window)?;
        capture.save(&captures.join(format!("{name}.bmp")));
        let lines = screen::read_text(&capture)?;
        Ok(lines
            .iter()
            .filter(|line| line.x < capture.width / 4)
            .filter(|line| cleaned.iter().any(|name| name == line.text.trim_start_matches(['#', ' '])))
            .map(|line| (line.text.trim_start_matches(['#', ' ']).to_owned(), line.center()))
            .collect())
    };
    // Phoenix shows a change when it next builds the list, which a busy
    // server does every few seconds.
    let wait_for = |name: &str, done: &dyn Fn(&[(String, (i32, i32))]) -> bool, what: &str| -> Result {
        let deadline = Instant::now() + Duration::from_secs(45);
        loop {
            thread::sleep(Duration::from_secs(3));
            if done(&listed(name)?) {
                println!("{NAME}: {what}");
                return Ok(());
            }
            if Instant::now() > deadline {
                return Err(format!("{what} did not happen; see {name}.bmp"));
            }
        }
    };
    thread::sleep(Duration::from_secs(2));
    let shown = listed(NAME)?;
    if shown.is_empty() {
        return Err(format!("the list does not show any of {cleaned:?} as it is; see {NAME}.bmp"));
    }
    println!("{NAME}: the list shows {:?}", shown.iter().map(|(name, _)| name).collect::<Vec<_>>());
    // The plugin cleans categories' names too, and a list may start with
    // sections of its own: the row used is the first whose menu is a
    // channel's. Each menu looked at is closed again.
    let mut channel = None;
    for (index, (name, at)) in shown.iter().enumerate() {
        let menu = format!("{NAME}-row{}", index + 1);
        let read = open_menu(window, captures, &menu, *at, &[Some("Copy Channel ID")])?;
        screen::press_escape(window);
        thread::sleep(Duration::from_secs(1));
        if menu_has(&read, "Copy Channel ID") {
            channel = Some((name.clone(), *at));
            break;
        }
        println!("{NAME}: \"{name}\" is not a channel's row ({menu}-menu.bmp)");
    }
    let Some((first, at)) = channel else {
        return Err(format!("none of {:?} in the list opens a channel's menu", shown.iter().map(|(name, _)| name).collect::<Vec<_>>()));
    };
    // Right-clicking a channel opens its menu, not the channel.
    for round in 1..=2 {
        click_in_menu(window, captures, &format!("{NAME}-keep{round}"), at, Some("Copy Channel ID"), "Keep Original Name")?;
        phoenix.wait_for_log(KEPT, round, Duration::from_secs(15))?;
        if round == 1 {
            wait_for(&format!("{NAME}-kept"), &|now| !now.iter().any(|(name, _)| *name == first), &format!("\"{first}\" kept its own name"))?;
        } else {
            wait_for(&format!("{NAME}-again"), &|now| now.iter().any(|(name, _)| *name == first), &format!("\"{first}\" is cleaned again"))?;
        }
    }
    switch_off(phoenix, captures, "protonncord.clean-channel-name", "no plugin names channels any more")?;
    wait_for(&format!("{NAME}-off"), &|now| now.is_empty(), "switched off, the list shows Phoenix's names again")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_caret_after_a_timestamp_is_not_read_as_text() {
        assert_eq!(caret_dropped("3secondsagol"), "3secondsago");
        assert_eq!(caret_dropped("3secondsago"), "3secondsago");
        // Only after the timestamp: anything else is left to fail the check.
        assert_eq!(caret_dropped("qwertyl"), "qwertyl");
    }

    #[test]
    fn puts_back_digits_read_as_letters() {
        assert_eq!(as_digits("1796S37672"), "1796537672");
        assert_eq!(as_digits("l79O"), "1790");
        assert_eq!(as_digits("1796537672"), "1796537672");
    }
}
