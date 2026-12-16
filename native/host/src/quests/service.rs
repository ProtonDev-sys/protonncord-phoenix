use crate::{net, send, session, settings, window};
use serde::Deserialize;
use serde_json::Value;
use std::{collections::BTreeMap, ffi::c_void, sync::{LazyLock, Mutex, PoisonError}};
use windows_sys::Win32::Media::Audio::{PlaySoundW, SND_ASYNC, SND_FILENAME, SND_NODEFAULT};

#[derive(Clone, Deserialize, Default)]
#[serde(default)]
pub(crate) struct View {
    pub account: u64,
    pub title: String,
    pub description: String,
    pub actions: Vec<ViewAction>,
    pub cards: Vec<Card>,
    /// Buttons that take the place of Discord's own on quests' tiles.
    pub tiles: Vec<TileButton>,
}

impl View {
    /// Whether the view is a page of its own, in place of Quest Home, and not
    /// only buttons on Discord's.
    fn is_page(&self) -> bool {
        !self.title.is_empty() || !self.description.is_empty() || !self.actions.is_empty() || !self.cards.is_empty()
    }
}

/// A plugin's button on one quest's tile in Quest Home.
#[derive(Clone, Deserialize, Default)]
#[serde(default)]
pub(crate) struct TileButton {
    /// The quest's ID.
    pub quest: String,
    pub label: String,
    /// What the plugin's settings handler is sent when it is clicked.
    pub action: String,
}

#[derive(Clone, Deserialize, Default)]
#[serde(default)]
pub(crate) struct ViewAction {
    pub id: String,
    pub label: String,
}

#[derive(Clone, Deserialize, Default)]
#[serde(default)]
pub(crate) struct Card {
    pub id: String,
    pub title: String,
    pub description: String,
    pub color: Option<u32>,
    pub progress: String,
    pub actions: Vec<ViewAction>,
}

#[derive(Clone, Deserialize, Default)]
#[serde(default, rename_all = "camelCase")]
struct Options {
    disable_quests_everything: bool,
    disable_account_panel_promo: bool,
    disable_account_panel_quest_progress: bool,
}

#[derive(Default)]
struct Registration {
    plugin: String,
    options: Options,
    view: Option<View>,
    /// The view's tile buttons, by quest: the label, then the action.
    tiles: BTreeMap<u64, (&'static str, String)>,
}

static REGISTRY: LazyLock<Mutex<BTreeMap<u64, Registration>>> = LazyLock::new(|| Mutex::new(BTreeMap::new()));

pub(crate) fn revoke(owner: u64) {
    if REGISTRY.lock().unwrap_or_else(PoisonError::into_inner).remove(&owner).is_some() {
        window::refresh();
    }
}

pub(crate) fn configure(owner: u64, plugin: &str, json: &str) -> Result<(), String> {
    let options: Options = serde_json::from_str(json).map_err(|_| "invalid Questify settings")?;
    let mut registry = REGISTRY.lock().unwrap_or_else(PoisonError::into_inner);
    let state = registry.entry(owner).or_default();
    state.plugin = plugin.to_owned();
    state.options = options;
    drop(registry);
    window::refresh();
    Ok(())
}

pub(crate) fn publish(owner: u64, plugin: &str, json: &str) -> Result<(), String> {
    let view: View = serde_json::from_str(json).map_err(|_| "invalid Questify view")?;
    if view.cards.len() > 100
        || view.actions.len() > 24
        || view.cards.iter().any(|card| card.actions.len() > 8)
        || view.tiles.len() > 100
    {
        return Err("Questify view exceeds the row limit".into());
    }
    let mut tiles = BTreeMap::new();
    for tile in &view.tiles {
        let quest = tile.quest.parse::<u64>().ok().filter(|_| snowflake(&tile.quest)).ok_or("invalid quest ID on a tile button")?;
        if !label_fits(&tile.label) {
            return Err("a tile button's label must be 1 to 32 characters on one line".into());
        }
        if tile.action.is_empty() || tile.action.len() > 64 || !tile.action.bytes().all(|byte| byte.is_ascii_graphic()) {
            return Err("a tile button's action must be 1 to 64 printable ASCII bytes".into());
        }
        tiles.insert(quest, (intern_label(&tile.label)?, tile.action.clone()));
    }
    let mut registry = REGISTRY.lock().unwrap_or_else(PoisonError::into_inner);
    let state = registry.entry(owner).or_default();
    state.plugin = plugin.to_owned();
    state.view = Some(view);
    state.tiles = tiles;
    drop(registry);
    window::refresh();
    Ok(())
}

fn label_fits(label: &str) -> bool {
    let count = label.chars().count();
    (1..=32).contains(&count) && !label.chars().any(char::is_control) && !label.trim().is_empty()
}

/// Most different labels tile buttons may have had: each is kept for good,
/// since Phoenix holds on to the buttons it built with them.
const MOST_LABELS: usize = 512;
static LABELS: LazyLock<Mutex<std::collections::BTreeSet<&'static str>>> = LazyLock::new(|| Mutex::new(std::collections::BTreeSet::new()));

fn intern_label(label: &str) -> Result<&'static str, String> {
    let mut labels = LABELS.lock().unwrap_or_else(PoisonError::into_inner);
    if let Some(&kept) = labels.get(label) {
        return Ok(kept);
    }
    if labels.len() >= MOST_LABELS {
        return Err("too many different tile button labels".into());
    }
    let kept = settings::intern(label);
    labels.insert(kept);
    Ok(kept)
}

/// The registration whose tile buttons Quest Home shows: the last that
/// published a view for the signed-in account.
fn with_tiles<T>(quest: u64, then: impl FnOnce(&Registration, &(&'static str, String)) -> T) -> Option<T> {
    let account = send::account()?;
    let registry = REGISTRY.lock().unwrap_or_else(PoisonError::into_inner);
    let state = registry.values().rev().find(|state| state.view.as_ref().is_some_and(|view| view.account == account))?;
    state.tiles.get(&quest).map(|tile| then(state, tile))
}

/// The label of the plugin's button on `quest`'s tile, if it has one.
pub(super) fn tile_label(quest: u64) -> Option<&'static str> {
    with_tiles(quest, |_, &(label, _)| label)
}

/// Sends the plugin the action of its button on `quest`'s tile.
pub(super) fn tile_clicked(quest: u64) {
    if let Some((plugin, action)) = with_tiles(quest, |state, (_, action)| (state.plugin.clone(), action.clone())) {
        settings::dispatch(&plugin, &action, 0, 0);
    }
}

pub(super) fn render_home(output: *mut c_void) -> bool {
    let account = send::account();
    let view = {
        let registry = REGISTRY.lock().unwrap_or_else(PoisonError::into_inner);
        let Some(state) = registry.values().last() else { return false; };
        if state.options.disable_quests_everything {
            return settings::quest_home(output, &state.plugin, &View { title: "Quests disabled".into(), ..View::default() });
        }
        state.view.as_ref().filter(|view| Some(view.account) == account && view.is_page()).map(|view| (state.plugin.clone(), view.clone()))
    };
    view.is_some_and(|(plugin, view)| settings::quest_home(output, &plugin, &view))
}

fn snowflake(value: &str) -> bool {
    (17..=20).contains(&value.len()) && value.bytes().all(|byte| byte.is_ascii_digit()) && value.parse::<u64>().is_ok_and(|value| value != 0)
}

fn allowed(method: &str, path: &str) -> bool {
    if path.bytes().any(|byte| byte <= 0x20 || byte >= 0x7f) || path.contains(['#', '\\']) { return false; }
    // A DM channel names the call that stream quests' heartbeats report.
    if method == "GET" && matches!(path, "/quests/@me" | "/quests/@me/claimed" | "/oauth2/tokens" | "/users/@me/channels") { return true; }
    let parts: Vec<_> = path.split('/').collect();
    match parts.as_slice() {
        ["", "quests", id] => method == "GET" && snowflake(id),
        ["", "quests", id, route] => method == "POST" && snowflake(id) && matches!(*route, "enroll" | "video-progress" | "heartbeat" | "claim-reward"),
        ["", "oauth2", "tokens", id] => method == "DELETE" && snowflake(id),
        ["", "applications", id, "proxy-ticket"] => method == "POST" && snowflake(id),
        _ if method == "POST" => path.strip_prefix("/oauth2/authorize?client_id=")
            .and_then(|rest| rest.strip_suffix("&response_type=code&scope=identify%20applications.entitlements&state="))
            .is_some_and(snowflake),
        _ => false,
    }
}

pub(crate) fn request(account: u64, method: &str, path: &str, body: &str, active: impl Fn() -> bool) -> Result<(u32, String), String> {
    if account == 0 || Some(account) != send::account() || !active() { return Err("quest session changed".into()); }
    if body.len() > 16 * 1024 { return Err("quest body is too large".into()); }
    if let Some(rest) = path.strip_prefix("/activity/") {
        let (app, route) = rest.split_once('/').ok_or("invalid activity path")?;
        if method != "POST" || !snowflake(app) || !matches!(route, "authorize" | "progress") { return Err("invalid activity operation".into()); }
        let value: Value = serde_json::from_str(body).map_err(|_| "invalid activity body")?;
        let quest = value["questId"].as_str().filter(|id| snowflake(id)).ok_or("invalid quest ID")?;
        let mut headers = vec![("Content-Type".into(), "application/json".into()), ("X-Discord-Quest-ID".into(), quest.to_owned())];
        if route == "progress" {
            let token = value["token"].as_str().filter(|token| !token.is_empty() && token.len() <= 8192 && token.bytes().all(|byte| byte.is_ascii_graphic())).ok_or("invalid activity token")?;
            headers.push(("X-Auth-Token".into(), token.to_owned()));
        }
        let host = format!("{app}.discordsays.com");
        if let Some(ticket) = value["proxyTicket"].as_str() {
            if ticket.len() > 4096 || !ticket.bytes().all(|byte| byte.is_ascii_graphic()) { return Err("invalid proxy ticket".into()); }
            let encoded: String = ticket.bytes().map(|byte| if byte.is_ascii_alphanumeric() || b"-_.~".contains(&byte) { (byte as char).to_string() } else { format!("%{byte:02X}") }).collect();
            headers.push(("Referer".into(), format!("https://{host}/?instance_id=example-cl-instance&platform=desktop&discord_proxy_ticket={encoded}")));
        }
        let payload = &value["payload"];
        let valid = if route == "authorize" {
            payload["code"].as_str().is_some_and(|code| !code.is_empty() && code.len() <= 4096 && !code.chars().any(char::is_control))
        } else { payload["progress"].as_u64().is_some_and(|target| target <= 86400) };
        if !valid { return Err("invalid activity payload".into()); }
        let path = if route == "authorize" { "/.proxy/acf/authorize" } else { "/.proxy/acf/quest/progress" };
        let (status, text) = crate::pace::send(account, "POST", &format!("/activity/{app}/{route}"), || {
            net::quest_request(&host, "POST", path, Some(&payload.to_string()), &headers).map(|(status, text)| (status, text.into_bytes()))
        })?;
        return Ok((status, String::from_utf8_lossy(&text).into_owned()));
    }
    if !allowed(method, path) { return Err("invalid quest route".into()); }
    if !body.is_empty() && serde_json::from_str::<Value>(body).is_err() { return Err("invalid quest JSON".into()); }
    // The routes above are the only ones a quest plugin can reach as the account.
    let (status, response) = session::api(method, path, (!body.is_empty() || method == "POST").then_some(if body.is_empty() { "{}" } else { body }))?;
    if !active() { return Err("quest session changed".into()); }
    let text = String::from_utf8(response).map_err(|_| "quest response is not text")?;
    Ok((status, text))
}

pub(crate) fn notify(title: &str, body: &str, sound: &str, volume: u32) -> Result<(), String> {
    window::balloon(0x51554659, "ProtonnCord Questify", title, body)?;
    if volume > 0 && let Some(path) = sound_file(sound) {
        let wide: Vec<u16> = std::os::windows::ffi::OsStrExt::encode_wide(path.as_os_str()).chain([0]).collect();
        // SAFETY: the path is NUL-terminated and Windows copies it before returning.
        unsafe { PlaySoundW(wide.as_ptr(), std::ptr::null_mut(), SND_ASYNC | SND_FILENAME | SND_NODEFAULT) };
    }
    Ok(())
}

/// The sound called `name` among the ones Windows comes with. A plugin
/// names the sound and nothing else: a path of its choosing would have the
/// host open any file on the PC, or one on a server of the plugin's.
pub(crate) fn sound_file(name: &str) -> Option<std::path::PathBuf> {
    let plain = !name.is_empty()
        && name.len() <= 64
        && name.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, ' ' | '-' | '_' | '.'))
        && !name.contains("..")
        && name.to_ascii_lowercase().ends_with(".wav");
    let path = std::path::Path::new(&std::env::var_os("SystemRoot")?).join("Media").join(name);
    (plain && path.is_file()).then_some(path)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn a_sound_is_one_of_windows_own_by_name() {
        assert!(sound_file("Windows Notify.wav").is_none_or(|path| path.ends_with("Media/Windows Notify.wav")));
        for name in [
            "",
            "C:/Windows/Media/tada.wav",
            r"C:\Windows\Media\tada.wav",
            r"..\..\Users\me\secret.wav",
            "../tada.wav",
            r"\\evil.example\share\x.wav",
            "tada.wav:stream",
            "tada.exe",
        ] {
            assert_eq!(sound_file(name), None, "{name}");
        }
    }

    #[test]
    fn tile_buttons_leave_quest_home_to_discord_and_are_checked() {
        let tiles = |tiles: &str| format!(r#"{{"account": 1, "tiles": {tiles}}}"#);
        let view: View = serde_json::from_str(&tiles(r#"[{"quest": "123456789012345678", "label": "Complete", "action": "complete:123456789012345678"}]"#)).unwrap();
        assert!(!view.is_page());
        assert!(serde_json::from_str::<View>(r#"{"account": 1, "title": "Quests"}"#).unwrap().is_page());
        // A plugin generation of its own, so the registry is not shared.
        let owner = u64::MAX - 7;
        assert!(publish(owner, "test", &tiles(r#"[{"quest": "123456789012345678", "label": "45% · Stop", "action": "stop:123456789012345678"}]"#)).is_ok());
        assert_eq!(REGISTRY.lock().unwrap()[&owner].tiles[&123_456_789_012_345_678].0, "45% · Stop");
        for bad in [
            r#"[{"quest": "12", "label": "Complete", "action": "complete:12"}]"#,
            r#"[{"quest": "123456789012345678", "label": "", "action": "complete"}]"#,
            r#"[{"quest": "123456789012345678", "label": "a label far too long for a tile button", "action": "complete"}]"#,
            r#"[{"quest": "123456789012345678", "label": "Two
lines", "action": "complete"}]"#,
            r#"[{"quest": "123456789012345678", "label": "Complete", "action": "has space"}]"#,
        ] {
            assert!(publish(owner, "test", &tiles(bad)).is_err(), "{bad}");
        }
        revoke(owner);
    }

    #[test]
    fn quest_routes_cannot_send_messages_or_escape_the_api() {
        assert!(allowed("GET", "/quests/@me"));
        assert!(allowed("POST", "/quests/123456789012345678/heartbeat"));
        assert!(!allowed("POST", "/channels/123456789012345678/messages"));
        assert!(!allowed("GET", "https://example.com/quests/@me"));
        assert!(!allowed("POST", "/quests/123456789012345678/../../users/@me"));
        assert!(!allowed("GET", "/quests/@me\r\nHeader:value"));
    }
}
