//! SongLink: Equicord's plugin of the same name for Phoenix. A message with
//! a link to a song shows, under it, links to the same song on the other
//! streaming services, found with song.link (Odesli).
//!
//! song.link's API now asks for a key, so the plugin reads the song's page
//! instead, which carries the same links as JSON. The renderer answers
//! from what it has already found and asks song.link about a new link in a
//! task; once the answer is in, it draws the messages again.

use protoncord_phoenix_api::{
    Host, LogLevel, PcStr, Plugin, Request, Status, export_plugin,
    options::{Opt, Options},
};
use protonncord_plugin_kit::render::{Change, message};
use serde_json::Value;
use std::{
    collections::HashMap,
    ffi::c_void,
    sync::{Arc, Mutex, MutexGuard, PoisonError},
    time::{Duration, Instant},
};

/// Each service: its switch, song.link's name for it, and what it is
/// called under the message.
const SERVICES: &[(&str, &str, &str)] = &[
    ("spotify", "spotify", "Spotify"),
    ("apple-music", "appleMusic", "Apple Music"),
    ("youtube-music", "youtubeMusic", "YouTube Music"),
    ("youtube", "youtube", "YouTube"),
    ("tidal", "tidal", "TIDAL"),
    ("deezer", "deezer", "Deezer"),
    ("soundcloud", "soundcloud", "SoundCloud"),
    ("amazon-music", "amazonMusic", "Amazon Music"),
];

const OPTIONS: &[Opt] = &[
    Opt::switch("title", "Title and artist", "", true),
    Opt::section("Services", ""),
    Opt::switch("spotify", "Spotify", "", true),
    Opt::switch("apple-music", "Apple Music", "", true),
    Opt::switch("youtube-music", "YouTube Music", "", true),
    Opt::switch("youtube", "YouTube", "", true),
    Opt::switch("tidal", "TIDAL", "", true),
    Opt::switch("deezer", "Deezer", "", true),
    Opt::switch("soundcloud", "SoundCloud", "", true),
    Opt::switch("amazon-music", "Amazon Music", "", true),
];

/// The hosts `song_link` knows, to tell most messages have no song link
/// without reading them.
const HOSTS: &[&str] = &["spotify.com", "music.apple.com", "itunes.apple.com", "music.youtube.com", "tidal.com", "deezer.com"];

/// The most song links looked up in one message.
const MOST_LINKS: usize = 3;
/// How long a failed lookup waits before it is tried again.
const RETRY: Duration = Duration::from_secs(300);
/// How many songs are kept at most.
const MOST_SONGS: usize = 500;
/// The largest song.link page read.
const MOST_PAGE: usize = 2 * 1024 * 1024;
/// The longest line under a message the host draws.
const MOST_LINE: usize = 300;

/// What song.link said about a link.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct Song {
    title: Option<(String, String)>,
    /// song.link's name of each service, and the link there.
    links: Vec<(String, String)>,
}

enum Lookup {
    Pending,
    Found(Song),
    Failed(Instant),
}

/// The song links in `text`, each once, in order: Spotify, Apple Music,
/// YouTube Music, TIDAL and Deezer songs and albums.
fn song_links(text: &str) -> Vec<String> {
    let mut found: Vec<String> = Vec::new();
    for (at, _) in text.match_indices("https://") {
        let link: String =
            text[at..].chars().take_while(|c| !c.is_whitespace() && !matches!(c, '<' | '>' | ')' | '(' | '"' | '|')).collect();
        if let Some(link) = song_link(&link)
            && !found.contains(&link)
        {
            found.push(link);
        }
        if found.len() == MOST_LINKS {
            break;
        }
    }
    found
}

/// `link` cut to the song it names, if it names one.
fn song_link(link: &str) -> Option<String> {
    let rest = link.strip_prefix("https://")?;
    let (address, query) = rest.split_once('?').unwrap_or((rest, ""));
    let (host, path) = address.split_once('/')?;
    let segments: Vec<&str> = path.split('/').filter(|segment| !segment.is_empty()).collect();
    let word = |text: &str| !text.is_empty() && text.bytes().all(|byte| byte.is_ascii_alphanumeric() || b"-_.%".contains(&byte));
    match (host, &segments[..]) {
        ("open.spotify.com" | "play.spotify.com", [kind @ ("track" | "album"), id, ..])
        | ("open.spotify.com", [_, kind @ ("track" | "album"), id, ..])
            if word(id) =>
        {
            Some(format!("https://open.spotify.com/{kind}/{id}"))
        }
        ("music.apple.com" | "itunes.apple.com", [country, kind @ ("album" | "song"), name, id, ..])
            if country.len() == 2 && word(name) && word(id) =>
        {
            let track = query.split('&').find(|pair| pair.starts_with("i=") && word(&pair[2..]));
            Some(format!("https://{host}/{country}/{kind}/{name}/{id}{}", track.map(|pair| format!("?{pair}")).unwrap_or_default()))
        }
        ("music.youtube.com", ["watch"]) => {
            let id = query.split('&').find_map(|pair| pair.strip_prefix("v="))?;
            word(id).then(|| format!("https://music.youtube.com/watch?v={id}"))
        }
        ("tidal.com" | "listen.tidal.com", segments) => {
            let segments = segments.strip_prefix(&["browse"]).unwrap_or(segments);
            match segments {
                [kind @ ("track" | "album"), id, ..] if id.bytes().all(|byte| byte.is_ascii_digit()) && !id.is_empty() => {
                    Some(format!("https://tidal.com/{kind}/{id}"))
                }
                _ => None,
            }
        }
        ("www.deezer.com" | "deezer.com", segments) => {
            let segments = match segments.first() {
                Some(language) if language.len() == 2 => &segments[1..],
                _ => segments,
            };
            match segments {
                [kind @ ("track" | "album"), id, ..] if id.bytes().all(|byte| byte.is_ascii_digit()) && !id.is_empty() => {
                    Some(format!("https://www.deezer.com/{kind}/{id}"))
                }
                _ => None,
            }
        }
        _ => None,
    }
}

/// `text` percent-encoded for a query.
fn encode(text: &str) -> String {
    let mut out = String::new();
    for byte in text.bytes() {
        if byte.is_ascii_alphanumeric() || b"-_.~".contains(&byte) {
            out.push(byte as char);
        } else {
            out.push_str(&format!("%{byte:02X}"));
        }
    }
    out
}

/// The song on a song.link page: the page's data, which it carries as
/// JSON in its `__NEXT_DATA__` script.
fn read_song(page: &[u8]) -> Option<Song> {
    const START: &str = "<script id=\"__NEXT_DATA__\" type=\"application/json\">";
    let page = std::str::from_utf8(page).ok()?;
    let data = &page[page.find(START)? + START.len()..];
    let data = &data[..data.find("</script>")?];
    let value: Value = serde_json::from_str(data).ok()?;
    let page = &value["props"]["pageProps"]["pageData"];
    let mut song = Song::default();
    for section in page["sections"].as_array()? {
        for link in section["links"].as_array().into_iter().flatten() {
            if let (Some(service), Some(url)) = (link["platform"].as_str(), link["url"].as_str())
                && url.starts_with("https://")
                && !url.contains(['<', '>', ' ', ')'])
                && !song.links.iter().any(|(known, _)| known == service)
            {
                song.links.push((service.to_owned(), url.to_owned()));
            }
        }
    }
    let entity = &page["entityData"];
    if let (Some(title), Some(artist)) = (entity["title"].as_str(), entity["artistName"].as_str()) {
        song.title = Some((title.to_owned(), artist.to_owned()));
    }
    (!song.links.is_empty()).then_some(song)
}

/// Where a song.link redirect sends: its body is the address, on
/// song.link itself.
fn redirect(body: &[u8]) -> Option<String> {
    let target = std::str::from_utf8(body).ok()?.trim();
    (target.starts_with("https://song.link/") && !target.contains(char::is_whitespace) && target.len() < 300).then(|| target.to_owned())
}

/// Markdown characters escaped, so a title is drawn as written.
fn plain(text: &str) -> String {
    let mut out = String::new();
    for c in text.chars().filter(|c| !c.is_control()).take(120) {
        if "\\*_~`|[]()<>#-:".contains(c) {
            out.push('\\');
        }
        out.push(c);
    }
    out
}

/// song.link's name of the service `link` is on.
fn service_of(link: &str) -> &'static str {
    let host = link.trim_start_matches("https://").split('/').next().unwrap_or_default();
    match host {
        "open.spotify.com" => "spotify",
        "music.apple.com" | "itunes.apple.com" => "appleMusic",
        "music.youtube.com" => "youtubeMusic",
        "tidal.com" => "tidal",
        "www.deezer.com" => "deezer",
        _ => "",
    }
}

/// A search for the song on `service`, for the ones song.link names without
/// a link to the song there.
fn search(service: &str, song: &Song) -> Option<String> {
    let (title, artist) = song.title.as_ref()?;
    let address = match service {
        "appleMusic" => "https://music.apple.com/search?term=",
        "youtubeMusic" => "https://music.youtube.com/search?q=",
        "youtube" => "https://www.youtube.com/results?search_query=",
        "soundcloud" => "https://soundcloud.com/search?q=",
        _ => return None,
    };
    let words: String = format!("{title} {artist}").chars().take(80).collect();
    Some(format!("{address}{}", encode(&words)))
}

/// The lines under a message for `song`, whose link was on `source`: its
/// title, then its links on the other chosen services, or a search there,
/// as many to a line as fit.
fn lines(song: &Song, source: &str, title: bool, chosen: impl Fn(&str) -> bool) -> Vec<String> {
    let mut lines = Vec::new();
    if title && let Some((name, artist)) = &song.title {
        lines.push(format!("♪ {} by {}", plain(name), plain(artist)));
    }
    let mut line = String::new();
    for (switch, service, shown) in SERVICES {
        if !chosen(switch) || *service == source {
            continue;
        }
        let link = song.links.iter().find(|(known, _)| known == service).map(|(_, url)| url.clone());
        let Some(url) = link.or_else(|| search(service, song)) else { continue };
        let link = format!("[{shown}](<{url}>)");
        if link.len() > MOST_LINE {
            continue;
        }
        if !line.is_empty() && line.len() + 3 + link.len() > MOST_LINE {
            lines.push(std::mem::take(&mut line));
        }
        if !line.is_empty() {
            line.push_str(" · ");
        }
        line.push_str(&link);
    }
    if !line.is_empty() {
        lines.push(line);
    }
    lines
}

struct Shared {
    host: Host,
    options: Options,
    songs: Mutex<HashMap<String, Lookup>>,
}

impl Shared {
    fn log(&self, level: LogLevel, message: &str) {
        self.host.log(level, &format!("SongLink: {message}"));
    }

    fn songs(&self) -> MutexGuard<'_, HashMap<String, Lookup>> {
        self.songs.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// The lines to draw under a message reading `content`.
    fn render(self: &Arc<Self>, content: &str) -> Option<Change> {
        let links = song_links(content);
        if links.is_empty() {
            return None;
        }
        let mut change = Change::default();
        let mut unknown = Vec::new();
        {
            let mut songs = self.songs();
            for link in links {
                match songs.get(&link) {
                    Some(Lookup::Found(song)) => {
                        let chosen = |switch: &str| self.options.on(switch);
                        change.accessories.extend(lines(song, service_of(&link), self.options.on("title"), chosen));
                    }
                    Some(Lookup::Pending) => {}
                    Some(Lookup::Failed(at)) if at.elapsed() < RETRY => {}
                    _ => {
                        // Kept songs stay few: past the limit, all but the
                        // lookups under way are forgotten.
                        if songs.len() >= MOST_SONGS {
                            songs.retain(|_, lookup| matches!(lookup, Lookup::Pending));
                        }
                        songs.insert(link.clone(), Lookup::Pending);
                        unknown.push(link);
                    }
                }
            }
        }
        for link in unknown {
            let (shared, asked) = (Arc::clone(self), link.clone());
            match self.host.tasks().and_then(|tasks| tasks.spawn(move || shared.look_up(asked))) {
                // A dropped handle would cancel the lookup.
                Ok(task) => task.detach(),
                Err(_) => {
                    self.songs().insert(link, Lookup::Failed(Instant::now()));
                }
            }
        }
        change.accessories.truncate(8);
        (!change.accessories.is_empty()).then_some(change)
    }

    /// Asks song.link about `link`, keeps the answer and draws again.
    fn look_up(&self, link: String) {
        // song.link answers a link with a redirect to the song's page.
        let fetch = |url: &str| {
            self.host.net().and_then(|net| {
                net.request(&Request { timeout: Duration::from_secs(20), max_response: MOST_PAGE, ..Request::get(url) })
            })
        };
        let mut answer = fetch(&format!("https://song.link/{}", encode(&link)));
        if let Ok((300..=399, body)) = &answer
            && let Some(page) = redirect(body)
        {
            answer = fetch(&page);
        }
        let lookup = match answer {
            Ok((200, body)) => match read_song(&body) {
                Some(song) => {
                    self.log(LogLevel::INFO, &format!("found the song on {} services", song.links.len()));
                    Lookup::Found(song)
                }
                None => {
                    self.log(LogLevel::WARN, "song.link's page had no links");
                    Lookup::Failed(Instant::now())
                }
            },
            Ok((status, _)) => {
                self.log(LogLevel::WARN, &format!("song.link answered {status}"));
                Lookup::Failed(Instant::now())
            }
            Err(status) => {
                self.log(LogLevel::WARN, &format!("could not reach song.link ({status:?})"));
                Lookup::Failed(Instant::now())
            }
        };
        let found = matches!(lookup, Lookup::Found(_));
        self.songs().insert(link, lookup);
        if found && let Ok(render) = self.host.render() {
            let _ = render.refresh();
        }
    }
}

struct SongLink {
    shared: Arc<Shared>,
}

impl Plugin for SongLink {
    fn new(host: Host) -> Result<Self, Status> {
        let options = Options::load(host, OPTIONS)?;
        Ok(Self { shared: Arc::new(Shared { host, options, songs: Mutex::new(HashMap::new()) }) })
    }

    fn start(&mut self) -> Result<(), Status> {
        let user = (self as *mut Self).cast();
        let shared = Arc::clone(&self.shared);
        shared.options.publish("SongLink", "Links to a song show the same song on other streaming services.")?;
        // SAFETY: the plugin instance outlives the registration; the host
        // drains events before dropping it.
        unsafe { shared.options.settings().set_handler(Some(on_event), user)? };
        let renderer = Arc::clone(&shared);
        shared.host.render()?.set(move |shown| {
            if !HOSTS.iter().any(|host| shown.json.contains(host)) {
                return None;
            }
            renderer.render(&message(shown.json)?.content)?.answer()
        })
    }
}

unsafe extern "C" fn on_event(user: *mut c_void, id: PcStr, _channel: u64, value: u8) {
    let _ = std::panic::catch_unwind(|| {
        // SAFETY: the user pointer is the plugin instance.
        let plugin = unsafe { &*user.cast::<SongLink>() };
        if let Ok(id) = unsafe { id.as_str() }
            && plugin.shared.options.handle(id, value) == Ok(true)
            && let Ok(render) = plugin.shared.host.render()
        {
            let _ = render.refresh();
        }
    });
}

export_plugin! {
    type: SongLink,
    id: "protonncord.song-link",
    name: "SongLink",
    version: "0.1.0",
    capabilities: ["render", "net", "tasks", "settings", "storage"]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn song_links_are_found_and_cut() {
        let text = "listen https://open.spotify.com/track/4cOdK2wGLETKBW3PvgPWqT?si=abc and \
                    <https://music.apple.com/gb/album/whenever/1440857781?i=1440857800&ls=1> \
                    https://open.spotify.com/intl-de/track/4cOdK2wGLETKBW3PvgPWqT";
        assert_eq!(
            song_links(text),
            [
                "https://open.spotify.com/track/4cOdK2wGLETKBW3PvgPWqT",
                "https://music.apple.com/gb/album/whenever/1440857781?i=1440857800",
            ]
        );
        assert_eq!(song_links("https://music.youtube.com/watch?v=dQw4w9WgXcQ&list=x"), ["https://music.youtube.com/watch?v=dQw4w9WgXcQ"]);
        assert_eq!(song_links("https://tidal.com/browse/track/1234"), ["https://tidal.com/track/1234"]);
        assert_eq!(song_links("https://www.deezer.com/fr/track/3135556"), ["https://www.deezer.com/track/3135556"]);
        assert!(song_links("https://open.spotify.com/playlist/abc https://example.org/track/1").is_empty());
    }

    #[test]
    fn pages_are_read() {
        let page = br#"<html><script id="__NEXT_DATA__" type="application/json">{"props":{"pageProps":{"pageData":{
            "entityData":{"title":"Never Gonna Give You Up","artistName":"Rick Astley"},
            "sections":[{"links":[]},{"links":[{"platform":"spotify","url":"https://open.spotify.com/track/y"},
            {"platform":"appleMusic","show":true},{"platform":"deezer","url":"https://www.deezer.com/track/1"},
            {"platform":"bad","url":"javascript:alert(1)"}]},{"links":[{"platform":"spotify","url":"https://x"}]}]}}}}
            </script></html>"#;
        let song = read_song(page).unwrap();
        assert_eq!(song.title, Some(("Never Gonna Give You Up".into(), "Rick Astley".into())));
        assert_eq!(
            song.links,
            [("spotify".into(), "https://open.spotify.com/track/y".into()), ("deezer".into(), "https://www.deezer.com/track/1".into())]
        );
        assert!(read_song(b"<html></html>").is_none());
    }

    #[test]
    fn redirects_stay_on_song_link() {
        assert_eq!(redirect(b"https://song.link/s/abc").as_deref(), Some("https://song.link/s/abc"));
        assert!(redirect(b"https://example.org/s/abc").is_none());
        assert!(redirect(b"/https:/www.deezer.com/track/1").is_none());
    }

    #[test]
    fn lines_fit_and_follow_the_switches() {
        let song = Song {
            title: Some(("A *bold* [song]".into(), "Artist".into())),
            links: SERVICES.iter().map(|(_, service, _)| (service.to_string(), format!("https://example.org/{}", "x".repeat(60)))).collect(),
        };
        let all = lines(&song, "", true, |_| true);
        assert_eq!(all[0], "♪ A \\*bold\\* \\[song\\] by Artist");
        assert!(all.len() > 2, "the links need more than one line");
        assert!(all.iter().all(|line| line.chars().count() <= MOST_LINE));
        let some = lines(&song, "", false, |switch| switch == "tidal");
        assert_eq!(some.len(), 1);
        assert!(some[0].starts_with("[TIDAL](<https://example.org/"));
        assert!(lines(&song, "tidal", false, |switch| switch == "tidal").is_empty());
        assert_eq!(service_of("https://open.spotify.com/track/x"), "spotify");
    }

    #[test]
    fn services_without_a_link_get_a_search() {
        let mut song = Song {
            title: Some(("Halo (Live)".into(), "Beyoncé".into())),
            links: vec![("tidal".into(), "https://tidal.com/track/1".into())],
        };
        assert_eq!(
            lines(&song, "", false, |switch| ["apple-music", "tidal", "deezer"].contains(&switch)),
            ["[Apple Music](<https://music.apple.com/search?term=Halo%20%28Live%29%20Beyonc%C3%A9>) · [TIDAL](<https://tidal.com/track/1>)"]
        );
        song.title = None;
        assert_eq!(lines(&song, "", false, |_| true), ["[TIDAL](<https://tidal.com/track/1>)"]);
    }

    #[test]
    fn every_song_link_is_on_a_host_looked_for() {
        for link in [
            "https://play.spotify.com/track/x",
            "https://itunes.apple.com/gb/album/a/1",
            "https://music.apple.com/gb/album/a/1",
            "https://music.youtube.com/watch?v=x",
            "https://listen.tidal.com/track/1",
            "https://deezer.com/track/1",
        ] {
            assert!(song_link(link).is_some() && HOSTS.iter().any(|host| link.contains(host)), "{link}");
        }
    }

    #[test]
    fn queries_are_encoded() {
        assert_eq!(encode("https://a.b/c?d=e&f"), "https%3A%2F%2Fa.b%2Fc%3Fd%3De%26f");
    }
}
