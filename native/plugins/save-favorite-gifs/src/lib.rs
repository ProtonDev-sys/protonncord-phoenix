//! SaveFavoriteGIFs: Equicord's plugin of the same name for Phoenix. A
//! button on its page downloads every favourite GIF of the account, a few at
//! a time, and asks where to save them, in one ZIP archive. The button's row
//! counts them, and stops it. `favorites.txt` in the archive has the link of
//! each, for those whose host it may not reach.

use protoncord_phoenix_api::{
    FAVORITE_GIFS, Host, LogLevel, PcStr, Plugin, Request, SettingsItem, Status, export_plugin,
};
use protonncord_plugin_kit::{
    fetch,
    zip::{self, Archive},
};
use serde_json::Value;
use std::{
    collections::{BTreeSet, HashSet},
    ffi::c_void,
    sync::{
        Arc, Mutex, PoisonError,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
};

const DESCRIPTION: &str = "Save all your favourite GIFs at once, in one ZIP archive.";
/// The hosts the manifest lets it download from.
const HOSTS: &str = include_str!("../plugin.json");
/// The most bytes of one GIF, and the most the host saves at once.
const MAX_ONE: usize = 64 << 20;
const MAX_SAVE: u64 = 192 << 20;
const LINKS: &str = "favorites.txt";
/// How long after it starts the button does not stop it: the second click of
/// a double click on Save All is not one on Stop.
const DOUBLE_CLICK: Duration = Duration::from_secs(1);

/// One favourite GIF: where Discord links it and where its media is.
#[derive(Debug, PartialEq, Eq)]
struct Gif {
    url: String,
    src: String,
    video: bool,
}

fn gifs(json: &str) -> Vec<Gif> {
    let Ok(Value::Array(list)) = serde_json::from_str(json) else { return Vec::new() };
    list.iter()
        .filter_map(|gif| {
            let url = gif["url"].as_str()?.to_owned();
            let src = gif["src"].as_str().filter(|src| !src.is_empty()).unwrap_or(&url).to_owned();
            // Discord's format 2 is a video; 1 an image.
            Some(Gif { url, src, video: gif["format"].as_u64() == Some(2) })
        })
        .collect()
}

/// The hosts listed under `net` in the manifest.
fn allowed_hosts() -> Vec<String> {
    let manifest: Value = serde_json::from_str(HOSTS).unwrap_or_default();
    manifest["permissions"]["net"].as_array().into_iter().flatten().filter_map(|host| host.as_str().map(str::to_owned)).collect()
}

fn host_of(url: &str) -> Option<&str> {
    let rest = url.strip_prefix("https://")?;
    let end = rest.find(['/', '?', '#']).unwrap_or(rest.len());
    Some(&rest[..end]).filter(|host| !host.contains(['@', ':']))
}

/// The file's name in the archive: its place in the list, then the last
/// part of its link, cleaned of what Windows does not allow, with an
/// extension.
fn file_name(index: usize, gif: &Gif, used: &mut HashSet<String>) -> String {
    let path = gif.src.split(['?', '#']).next().unwrap_or_default();
    let last = path.rsplit('/').next().unwrap_or_default();
    let mut base: String = last
        .chars()
        .map(|character| if character.is_ascii_alphanumeric() || "-_.".contains(character) { character } else { '_' })
        .take(80)
        .collect();
    if base.trim_matches('.').is_empty() {
        base = "gif".into();
    }
    if !base.contains('.') {
        base.push_str(if gif.video { ".mp4" } else { ".gif" });
    }
    let mut name = format!("{:03}-{base}", index + 1);
    let mut again = 1;
    while !used.insert(name.to_lowercase()) {
        name = format!("{:03}-{again}-{base}", index + 1);
        again += 1;
    }
    name
}

/// How a save ended: what the log says of it, and what its row says.
type Ending = (String, String);

/// The row's text for `got` of `all` GIFs saved.
fn saved(got: usize, all: usize) -> String {
    if got == all {
        format!("Saved all {all}")
    } else {
        format!("Saved {got} of {all}. The links of the others are in {LINKS}")
    }
}

struct State {
    host: Host,
    busy: AtomicBool,
    /// When the save began.
    began: Mutex<Instant>,
    /// Whether the GIFs are being downloaded, which the button then stops.
    running: AtomicBool,
    stop: AtomicBool,
    /// How far it is, or how it ended.
    status: Mutex<String>,
}

impl State {
    fn publish(&self) -> Result<(), Status> {
        let status = self.status.lock().unwrap_or_else(PoisonError::into_inner).clone();
        let label = if self.running.load(Ordering::Acquire) { "Stop" } else { "Save All" };
        self.host.settings()?.set_items(&[SettingsItem::Button { id: "save", title: "Favourite GIFs", subtitle: &status, label }])
    }

    fn show(&self, running: bool, status: String) {
        self.running.store(running, Ordering::Release);
        *self.status.lock().unwrap_or_else(PoisonError::into_inner) = status;
        let _ = self.publish();
    }

    /// The button: starts a save, or stops the one that downloads.
    fn clicked(&self) {
        let began = || self.began.lock().unwrap_or_else(PoisonError::into_inner);
        if self.busy.swap(true, Ordering::AcqRel) {
            if self.running.load(Ordering::Acquire) && began().elapsed() > DOUBLE_CLICK {
                self.stop.store(true, Ordering::Release);
            }
            return;
        }
        *began() = Instant::now();
        self.stop.store(false, Ordering::Release);
        self.host.log(LogLevel::INFO, "downloading your favourite GIFs");
        let (level, (log, shown)) = match self.save() {
            Ok(ending) => (LogLevel::INFO, ending),
            Err(ending) => (LogLevel::WARN, ending),
        };
        self.host.log(level, &log);
        self.show(false, shown);
        self.busy.store(false, Ordering::Release);
    }

    fn save(&self) -> Result<Ending, Ending> {
        let unread = |status: Status| {
            (format!("could not read your favourite GIFs: {status}"), "Your favourite GIFs could not be read".to_owned())
        };
        let json = self.host.expressions().map_err(unread)?.favorites(FAVORITE_GIFS).map_err(unread)?;
        let list = gifs(&json);
        if list.is_empty() {
            return Ok(("you have no favourite GIFs to save".into(), "You have no favourite GIFs".into()));
        }
        let all = list.len();
        self.show(true, format!("0 of {all}"));
        let net = self.host.net().map_err(|status| (format!("cannot download: {status}"), "They could not be downloaded".to_owned()))?;
        let hosts = allowed_hosts();
        let reachable = |gif: &Gif| host_of(&gif.src).is_some_and(|host| hosts.iter().any(|allowed| allowed == host));
        let elsewhere: BTreeSet<&str> =
            list.iter().filter(|gif| !reachable(gif)).map(|gif| host_of(&gif.src).unwrap_or("a link that is not HTTPS")).collect();
        if !elsewhere.is_empty() {
            let hosts: Vec<&str> = elsewhere.into_iter().collect();
            self.host.log(LogLevel::INFO, &format!("some GIFs are on hosts it may not download from: {}", hosts.join(", ")));
        }
        let get = |gif: &Gif| -> Option<Result<Vec<u8>, String>> {
            reachable(gif).then(|| match net.request(&Request { max_response: MAX_ONE, ..Request::get(&gif.src) }) {
                Ok((200, bytes)) => Ok(bytes),
                Ok((code, _)) => Err(format!("answered HTTP {code}")),
                Err(status) => Err(format!("could not be downloaded: {status}")),
            })
        };
        let links: String = list.iter().map(|gif| format!("{}\r\n", gif.url)).collect();
        let most = MAX_SAVE - zip::room(LINKS, links.len() as u64);
        let (mut archive, mut used) = (Archive::default(), HashSet::new());
        fetch::in_order(&list, get, |at, bytes| {
            match bytes.flatten() {
                Some(Ok(bytes)) => {
                    let name = file_name(at, &list[at], &mut used);
                    if archive.size_with(&name, bytes.len() as u64) > most || !archive.add(&name, &bytes) {
                        self.host.log(LogLevel::WARN, &format!("favourite GIF {} does not fit in the archive", at + 1));
                    }
                }
                Some(Err(why)) => self.host.log(LogLevel::WARN, &format!("favourite GIF {} {why}", at + 1)),
                None => {}
            }
            if (at + 1).is_multiple_of(fetch::AT_ONCE) {
                self.show(true, format!("{} of {all}", at + 1));
            }
            !self.stop.load(Ordering::Acquire)
        });
        if self.stop.load(Ordering::Acquire) {
            return Ok(("stopped downloading your favourite GIFs".into(), String::new()));
        }
        // Past stopping: the dialog has its own Cancel.
        self.show(false, format!("{all} of {all}"));
        let got = archive.files();
        archive.add(LINKS, links.as_bytes());
        let unsaved = |why: String| (why, "They could not be saved".to_owned());
        let archive = archive.finish().ok_or_else(|| unsaved("too much for one ZIP archive".into()))?;
        let desktop = self.host.desktop().map_err(|status| unsaved(format!("could not save: {status}")))?;
        if !desktop.save_file("favorite-gifs.zip", &archive).map_err(|status| unsaved(format!("could not save: {status}")))? {
            return Ok(("saved nothing: no place was chosen".into(), String::new()));
        }
        let log = if got == all {
            format!("saved all {got} favourite GIFs")
        } else {
            format!("saved {got} of {all} favourite GIFs; the others are listed by link")
        };
        Ok((log, saved(got, all)))
    }
}

unsafe extern "C" fn on_settings(user: *mut c_void, id: PcStr, _: u64, _: u8) {
    let _ = std::panic::catch_unwind(|| {
        // SAFETY: the plugin keeps the state alive until it stops, and the
        // host delivers no event after that.
        let state = unsafe { &*user.cast::<Arc<State>>() };
        let Ok(id) = (unsafe { id.as_str() }) else { return };
        if id == "save" {
            state.clicked();
        }
    });
}

struct SaveFavoriteGifs(Arc<State>);

impl Plugin for SaveFavoriteGifs {
    fn new(host: Host) -> Result<Self, Status> {
        Ok(Self(Arc::new(State {
            host,
            busy: AtomicBool::new(false),
            began: Mutex::new(Instant::now()),
            running: AtomicBool::new(false),
            stop: AtomicBool::new(false),
            status: Mutex::new(String::new()),
        })))
    }

    fn start(&mut self) -> Result<(), Status> {
        let settings = self.0.host.settings()?;
        settings.publish_page("SaveFavoriteGIFs", DESCRIPTION)?;
        self.0.publish()?;
        let user = (&raw const self.0).cast_mut().cast();
        // SAFETY: the plugin owns the Arc until it stops, and the host
        // drains settings events before unloading it.
        unsafe { settings.set_handler(Some(on_settings), user) }
    }

    fn stop(&mut self) -> Result<(), Status> {
        self.0.stop.store(true, Ordering::Release);
        Ok(())
    }
}

export_plugin! {
    type: SaveFavoriteGifs,
    id: "protonncord.save-favorite-gifs",
    name: "SaveFavoriteGIFs",
    version: "0.1.0",
    capabilities: ["expressions", "net", "desktop", "settings"]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_the_hosts_list() {
        let list = gifs(
            r#"[{"url":"https://tenor.com/view/a-1","src":"https://media.tenor.com/x/a.mp4","format":2},
                {"url":"https://i.imgur.com/b.gif","src":"","format":1},{"src":"no url"}]"#,
        );
        assert_eq!(
            list,
            [
                Gif { url: "https://tenor.com/view/a-1".into(), src: "https://media.tenor.com/x/a.mp4".into(), video: true },
                Gif { url: "https://i.imgur.com/b.gif".into(), src: "https://i.imgur.com/b.gif".into(), video: false },
            ]
        );
        assert!(gifs("not json").is_empty());
    }

    #[test]
    fn names_files_in_order_and_once() {
        let mut used = HashSet::new();
        let gif = |src: &str, video| Gif { url: String::new(), src: src.into(), video };
        assert_eq!(file_name(0, &gif("https://media.tenor.com/x/a b.mp4?x=1", true), &mut used), "001-a_b.mp4");
        assert_eq!(file_name(1, &gif("https://media.tenor.com/x/", false), &mut used), "002-gif.gif");
        assert_eq!(file_name(2, &gif("https://h/clip", true), &mut used), "003-clip.mp4");
        assert_eq!(file_name(2, &gif("https://h/clip", true), &mut used), "003-1-clip.mp4");
        assert_eq!(file_name(3, &gif("https://h/..", false), &mut used), "004-gif.gif");
    }

    #[test]
    fn the_row_says_how_many_were_saved() {
        assert_eq!(saved(12, 12), "Saved all 12");
        assert_eq!(saved(9, 12), "Saved 9 of 12. The links of the others are in favorites.txt");
    }

    #[test]
    fn downloads_only_from_the_listed_hosts() {
        let hosts = allowed_hosts();
        assert!(hosts.iter().any(|host| host == "media.tenor.com"));
        assert_eq!(host_of("https://media.tenor.com/x/a.mp4"), Some("media.tenor.com"));
        assert_eq!(host_of("https://user@media.tenor.com/x"), None);
        assert_eq!(host_of("https://media.tenor.com:444/x"), None);
        assert_eq!(host_of("http://media.tenor.com/x"), None);
    }

    #[test]
    fn the_manifest_matches_the_published_page() {
        let manifest: Value = serde_json::from_str(HOSTS).unwrap();
        assert_eq!(manifest["description"], DESCRIPTION);
        assert_eq!(manifest["settings"]["description"], DESCRIPTION);
        assert_eq!(manifest["settings"]["items"][0]["label"], "Save All");
        assert_eq!(manifest["capabilities"], serde_json::json!(["expressions", "net", "desktop", "settings"]));
    }
}
