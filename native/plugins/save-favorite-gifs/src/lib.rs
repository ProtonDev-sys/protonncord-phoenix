//! SaveFavoriteGIFs: Equicord's plugin of the same name for Phoenix. A
//! button on its page downloads every favourite GIF of the account and
//! asks where to save them, in one ZIP archive. A GIF whose host it may
//! not reach is listed by its link in `favorites.txt` in the archive.

use protoncord_phoenix_api::{
    FAVORITE_GIFS, Host, LogLevel, PcStr, Plugin, Request, SettingsItem, Status, export_plugin,
};
use protonncord_plugin_kit::zip;
use serde_json::Value;
use std::{
    collections::HashSet,
    ffi::c_void,
    sync::{
        Arc, Mutex, PoisonError,
        atomic::{AtomicBool, Ordering},
    },
};

const DESCRIPTION: &str = "Save all your favourite GIFs at once, in one ZIP archive.";
/// The hosts the manifest lets it download from.
const HOSTS: &str = include_str!("../plugin.json");
/// The most bytes of one GIF, and of all of them: the host saves at most
/// 192 MiB at a time, and the archive needs a little room of its own.
const MAX_ONE: usize = 64 << 20;
const MAX_TOTAL: usize = 184 << 20;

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

struct State {
    host: Host,
    status: Mutex<String>,
    busy: AtomicBool,
}

impl State {
    fn publish(&self) -> Result<(), Status> {
        let status = self.status.lock().unwrap_or_else(PoisonError::into_inner).clone();
        let mut items = vec![SettingsItem::Button {
            id: "save",
            title: "Favourite GIFs",
            subtitle: "Downloads them and asks where to save the archive",
            label: "Save All",
        }];
        if !status.is_empty() {
            items.push(SettingsItem::Text { title: "Latest", subtitle: &status });
        }
        self.host.settings()?.set_items(&items)
    }

    fn report(&self, line: String, level: LogLevel) {
        self.host.log(level, &line);
        *self.status.lock().unwrap_or_else(PoisonError::into_inner) = line;
        let _ = self.publish();
    }

    fn save(&self) -> Result<String, String> {
        let expressions = self.host.expressions().map_err(|status| format!("cannot read favourites: {status}"))?;
        let json = expressions.favorites(FAVORITE_GIFS).map_err(|status| format!("could not read your favourite GIFs: {status}"))?;
        let list = gifs(&json);
        if list.is_empty() {
            return Ok("you have no favourite GIFs to save".into());
        }
        let net = self.host.net().map_err(|status| format!("cannot download: {status}"))?;
        let hosts = allowed_hosts();
        let (mut files, mut used, mut listed, mut total) = (Vec::new(), HashSet::new(), String::new(), 0usize);
        let (mut skipped, mut elsewhere) = (0, std::collections::BTreeSet::new());
        for (index, gif) in list.iter().enumerate() {
            listed.push_str(&gif.url);
            listed.push_str("\r\n");
            let reachable = host_of(&gif.src).is_some_and(|host| hosts.iter().any(|allowed| allowed == host));
            let bytes = if !reachable {
                elsewhere.insert(host_of(&gif.src).unwrap_or("a link that is not HTTPS").to_owned());
                None
            } else {
                let request = Request { max_response: MAX_ONE, ..Request::get(&gif.src) };
                match net.request(&request) {
                    Ok((200, bytes)) if total + bytes.len() <= MAX_TOTAL => Some(bytes),
                    Ok((200, _)) => None,
                    Ok((code, _)) => {
                        self.host.log(LogLevel::WARN, &format!("favourite GIF {} answered HTTP {code}", index + 1));
                        None
                    }
                    Err(status) => {
                        self.host.log(LogLevel::WARN, &format!("could not download favourite GIF {}: {status}", index + 1));
                        None
                    }
                }
            };
            match bytes {
                Some(bytes) => {
                    total += bytes.len();
                    files.push((file_name(index, gif, &mut used), bytes));
                }
                None => skipped += 1,
            }
        }
        if !elsewhere.is_empty() {
            let hosts: Vec<&str> = elsewhere.iter().map(String::as_str).collect();
            self.host.log(LogLevel::INFO, &format!("some favourite GIFs are on hosts it may not download from: {}", hosts.join(", ")));
        }
        let got = files.len();
        files.push(("favorites.txt".into(), listed.into_bytes()));
        let archive = zip::stored(&files).ok_or("too much for one ZIP archive")?;
        let desktop = self.host.desktop().map_err(|status| format!("could not save: {status}"))?;
        if !desktop.save_file("favorite-gifs.zip", &archive).map_err(|status| format!("could not save: {status}"))? {
            return Ok("saved nothing: no place was chosen".into());
        }
        Ok(match skipped {
            0 => format!("saved all {got} favourite GIFs"),
            _ => format!("saved {got} of {} favourite GIFs; the others are listed by link", list.len()),
        })
    }
}

unsafe extern "C" fn on_settings(user: *mut c_void, id: PcStr, _: u64, _: u8) {
    let _ = std::panic::catch_unwind(|| {
        // SAFETY: the plugin keeps the state alive until it stops, and the
        // host delivers no event after that.
        let state = unsafe { &*user.cast::<Arc<State>>() };
        let Ok(id) = (unsafe { id.as_str() }) else { return };
        if id != "save" || state.busy.swap(true, Ordering::AcqRel) {
            return;
        }
        state.report("downloading your favourite GIFs".into(), LogLevel::INFO);
        match state.save() {
            Ok(line) => state.report(line, LogLevel::INFO),
            Err(line) => state.report(line, LogLevel::WARN),
        }
        state.busy.store(false, Ordering::Release);
    });
}

struct SaveFavoriteGifs(Arc<State>);

impl Plugin for SaveFavoriteGifs {
    fn new(host: Host) -> Result<Self, Status> {
        Ok(Self(Arc::new(State { host, status: Mutex::new(String::new()), busy: AtomicBool::new(false) })))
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
