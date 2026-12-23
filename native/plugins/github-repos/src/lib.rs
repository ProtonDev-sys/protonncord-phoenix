//! GithubRepos: Equicord's plugin of the same name for Phoenix. A profile
//! with a GitHub account connected shows that account's most starred
//! repositories under its bio, with their stars.
//!
//! The repositories are public data from GitHub's API, asked for by the
//! GitHub account's ID; nothing of the Discord account is sent. Phoenix
//! waits for the profile hook, so the hook waits for GitHub at most a
//! second and otherwise shows the profile without the list; the answer is
//! kept, so the next time the profile is shown it has it. An old answer is
//! shown while a new one is asked for.

use protoncord_phoenix_api::{
    Host, LogLevel, PcStr, Plugin, Request, Status, export_plugin,
    options::{Opt, Options},
};
use protonncord_plugin_kit::{
    plain,
    serde_json::{self, Value, json},
};
use std::{
    collections::HashMap,
    ffi::c_void,
    sync::{Arc, Condvar, Mutex, PoisonError},
    time::{Duration, Instant},
};

const TITLE: &str = "GithubRepos";
const DESCRIPTION: &str = "Shows the most starred repositories of a profile's GitHub account under its bio.";
const DESCRIPTIONS: &str = "descriptions";

const OPTIONS: &[Opt] = &[Opt::switch(DESCRIPTIONS, "Descriptions", "", true)];

/// How many repositories are shown, at most.
const SHOWN: usize = 5;
/// How long after GitHub was asked a profile waits for its answer.
const WAIT: Duration = Duration::from_secs(1);
/// How long an answer is new, and how long to wait after a failure.
const KEEP: Duration = Duration::from_secs(3600);
const RETRY: Duration = Duration::from_secs(600);
/// The most accounts kept.
const MOST_KEPT: usize = 200;
/// The longest line the host draws under a bio.
const MOST_LINE: usize = 300;

/// A repository as the lines show it.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Repo {
    name: String,
    stars: u64,
    description: Option<String>,
}

/// What GitHub said about an account's repositories.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Repos {
    login: String,
    total: usize,
    top: Vec<Repo>,
}

/// What is known of an account.
struct Lookup {
    /// GitHub's last good answer.
    repos: Option<Repos>,
    asked: Instant,
    /// How long from then on it is not asked again; `None` while it is
    /// being asked.
    rests: Option<Duration>,
}

/// Makes room for one more account: the one asked about longest ago goes.
fn make_room(kept: &mut HashMap<u64, Lookup>) {
    if kept.len() >= MOST_KEPT
        && let Some(oldest) = kept.iter().filter(|(_, lookup)| lookup.rests.is_some()).min_by_key(|(_, lookup)| lookup.asked).map(|(id, _)| *id)
    {
        kept.remove(&oldest);
    }
}

/// The GitHub account a profile has connected: its ID and login.
fn github(profile: &Value) -> Option<(u64, String)> {
    let account = profile["connected_accounts"].as_array()?.iter().find(|account| account["type"] == "github")?;
    let id = account["id"].as_str().and_then(|id| id.parse().ok()).or_else(|| account["id"].as_u64())?;
    let login = account["name"].as_str().filter(|login| !login.is_empty() && login.len() <= 39)?;
    login.bytes().all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_')).then(|| (id, login.to_owned()))
}

/// GitHub's list of repositories, most starred first.
fn read_repos(body: &[u8], login: &str) -> Option<Repos> {
    let list: Value = serde_json::from_slice(body).ok()?;
    let mut repos: Vec<Repo> = list
        .as_array()?
        .iter()
        .filter_map(|repo| {
            Some(Repo {
                name: repo["name"].as_str()?.to_owned(),
                stars: repo["stargazers_count"].as_u64().unwrap_or(0),
                description: repo["description"].as_str().map(str::trim).filter(|text| !text.is_empty()).map(str::to_owned),
            })
        })
        .collect();
    let total = repos.len();
    repos.sort_by(|a, b| b.stars.cmp(&a.stars).then_with(|| a.name.cmp(&b.name)));
    repos.truncate(SHOWN);
    Some(Repos { login: login.to_owned(), total, top: repos })
}

/// The lines under the bio.
fn lines(repos: &Repos, descriptions: bool) -> Vec<String> {
    let plural = if repos.total == 1 { "repository" } else { "repositories" };
    // GitHub gives at most 100 in one answer.
    let total = if repos.total >= 100 { "100+".to_owned() } else { repos.total.to_string() };
    let mut lines = vec![format!("**GitHub** · {} · {total} public {plural}", plain(&repos.login, 39))];
    for repo in &repos.top {
        let mut line = format!("★ {} · **{}**", repo.stars, plain(&repo.name, 100));
        if descriptions && let Some(description) = &repo.description {
            line.push_str(&format!(" · {}", plain(description, 120)));
        }
        // Escapes are counted, so cut by characters at the end.
        if line.chars().count() > MOST_LINE {
            line = line.chars().take(MOST_LINE - 1).collect::<String>() + "…";
        }
        lines.push(line);
    }
    lines
}

struct Shared {
    host: Host,
    options: Options,
    /// By GitHub account ID.
    kept: Mutex<HashMap<u64, Lookup>>,
    arrived: Condvar,
    /// When GitHub, which answers so many times an hour, may be asked again.
    limited: Mutex<Option<Instant>>,
}

impl Shared {
    fn answer(&self, repos: &Repos) -> String {
        json!({ "lines": lines(repos, self.options.on(DESCRIPTIONS)) }).to_string()
    }

    /// The profile hook: the lines for the profile's GitHub account, if
    /// GitHub answers in time.
    fn hook(self: &Arc<Self>, json: &str) -> Option<String> {
        let profile: Value = serde_json::from_str(json).ok()?;
        let (id, login) = github(&profile)?;
        let mut kept = self.kept.lock().unwrap_or_else(PoisonError::into_inner);
        let due = kept.get(&id).is_none_or(|lookup| lookup.rests.is_some_and(|rests| lookup.asked.elapsed() >= rests));
        let limited = self.limited.lock().unwrap_or_else(PoisonError::into_inner).is_some_and(|until| Instant::now() < until);
        if due && !limited {
            let repos = kept.remove(&id).and_then(|lookup| lookup.repos);
            make_room(&mut kept);
            kept.insert(id, Lookup { repos, asked: Instant::now(), rests: None });
            drop(kept);
            let shared = Arc::clone(self);
            let asking = self.host.tasks().and_then(|tasks| tasks.spawn(move || shared.fetch(id, &login)));
            kept = self.kept.lock().unwrap_or_else(PoisonError::into_inner);
            match asking {
                // Dropping the handle would cancel the fetch before it runs.
                Ok(asking) => asking.detach(),
                Err(_) => {
                    if let Some(lookup) = kept.get_mut(&id) {
                        lookup.rests = Some(RETRY);
                    }
                }
            }
        }
        loop {
            let lookup = kept.get(&id)?;
            if let Some(repos) = &lookup.repos {
                return Some(self.answer(repos));
            }
            // Counted from when it was asked: a profile is shown several
            // times in a row, and waits once.
            let left = WAIT.saturating_sub(lookup.asked.elapsed());
            if lookup.rests.is_some() || left.is_zero() {
                return None;
            }
            kept = self.arrived.wait_timeout(kept, left).unwrap_or_else(PoisonError::into_inner).0;
        }
    }

    fn fetch(&self, id: u64, login: &str) {
        let url = format!("https://api.github.com/user/{id}/repos?per_page=100&type=owner");
        let request = Request {
            headers: &[("Accept", "application/vnd.github+json")],
            timeout: Duration::from_secs(20),
            max_response: 4 << 20,
            ..Request::get(&url)
        };
        let found = match self.host.net().and_then(|net| net.request(&request)) {
            Ok((200, body)) => read_repos(&body, login),
            Ok((status, _)) => {
                self.host.log(LogLevel::WARN, &format!("GitHub answered {status}"));
                if matches!(status, 403 | 429) {
                    *self.limited.lock().unwrap_or_else(PoisonError::into_inner) = Some(Instant::now() + RETRY);
                }
                None
            }
            Err(status) => {
                self.host.log(LogLevel::WARN, &format!("could not reach GitHub: {status}"));
                None
            }
        };
        if let Some(repos) = &found {
            self.host.log(LogLevel::INFO, &format!("read {} repositories of a GitHub account", repos.total));
        }
        let mut kept = self.kept.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(lookup) = kept.get_mut(&id) {
            lookup.rests = Some(if found.is_some() { KEEP } else { RETRY });
            lookup.repos = found.or(lookup.repos.take());
        }
        self.arrived.notify_all();
    }
}

struct GithubRepos {
    shared: Arc<Shared>,
}

impl Plugin for GithubRepos {
    fn new(host: Host) -> Result<Self, Status> {
        let shared = Shared { host, options: Options::load(host, OPTIONS)?, kept: Mutex::new(HashMap::new()), arrived: Condvar::new(), limited: Mutex::new(None) };
        Ok(Self { shared: Arc::new(shared) })
    }

    fn start(&mut self) -> Result<(), Status> {
        let shared = &self.shared;
        shared.options.publish(TITLE, DESCRIPTION)?;
        let user = (&raw const self.shared).cast_mut().cast();
        // SAFETY: the plugin instance, and the Arc in it, outlive the
        // registration; the host drains events before dropping it.
        unsafe { shared.options.settings().set_handler(Some(on_event), user)? };
        let hook = Arc::clone(shared);
        shared.host.profiles()?.set(move |profile| {
            let answer = hook.hook(profile.json);
            if answer.is_some() {
                hook.host.log(LogLevel::INFO, "showed a GitHub account's repositories");
            }
            answer
        })
    }
}

unsafe extern "C" fn on_event(user: *mut c_void, id: PcStr, _channel: u64, value: u8) {
    let _ = std::panic::catch_unwind(|| {
        // SAFETY: the user pointer is the plugin's `Arc<Shared>`.
        let shared = unsafe { &*user.cast::<Arc<Shared>>() };
        if let Ok(id) = unsafe { id.as_str() } {
            let _ = shared.options.handle(id, value);
        }
    });
}

export_plugin! {
    type: GithubRepos,
    id: "protonncord.github-repos",
    name: "GithubRepos",
    version: "0.1.0",
    capabilities: ["profiles", "net", "tasks", "settings", "storage"]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_the_github_account_of_a_profile() {
        let profile = json!({"connected_accounts": [{"type": "steam", "id": "1", "name": "x"},
            {"type": "github", "id": "72932384", "name": "ProtonDev-sys", "verified": true}]});
        assert_eq!(github(&profile), Some((72_932_384, "ProtonDev-sys".into())));
        // An ID may be a number, and an old login or a company's has a `_`.
        assert_eq!(github(&json!({"connected_accounts": [{"type": "github", "id": 7, "name": "a_b"}]})), Some((7, "a_b".into())));
        assert_eq!(github(&json!({"connected_accounts": [{"type": "github", "id": "1", "name": "a/b"}]})), None);
        assert_eq!(github(&json!({"connected_accounts": []})), None);
    }

    #[test]
    fn repositories_are_listed_most_starred_first() {
        let body = br#"[{"name":"small","stargazers_count":1,"description":null},
            {"name":"big","stargazers_count":120,"description":"A *big* one"},
            {"name":"mid","stargazers_count":7,"description":"  "}]"#;
        let repos = read_repos(body, "someone").unwrap();
        assert_eq!(repos.total, 3);
        assert_eq!(repos.top.iter().map(|repo| repo.name.as_str()).collect::<Vec<_>>(), ["big", "mid", "small"]);
        let shown = lines(&repos, true);
        assert_eq!(shown[0], "**GitHub** · someone · 3 public repositories");
        assert_eq!(shown[1], "★ 120 · **big** · A \\*big\\* one");
        assert_eq!(shown[2], "★ 7 · **mid**");
        assert_eq!(lines(&repos, false)[1], "★ 120 · **big**");
        assert_eq!(read_repos(b"{}", "x"), None);
    }

    #[test]
    fn lines_stay_within_what_the_host_draws() {
        let repo = Repo { name: "n".repeat(300), stars: 1, description: Some("d".repeat(300)) };
        let repos = Repos { login: "a".into(), total: 1, top: vec![repo] };
        assert!(lines(&repos, true).iter().all(|line| line.chars().count() <= MOST_LINE));
    }

    #[test]
    fn the_account_asked_about_longest_ago_makes_room() {
        let start = Instant::now();
        let mut kept: HashMap<u64, Lookup> = (0..MOST_KEPT as u64)
            .map(|id| (id, Lookup { repos: None, asked: start + Duration::from_secs(id), rests: (id != 0).then_some(KEEP) }))
            .collect();
        make_room(&mut kept);
        // The first is still being asked about.
        assert_eq!((kept.len(), kept.contains_key(&0), kept.contains_key(&1)), (MOST_KEPT - 1, true, false));
        make_room(&mut kept);
        assert_eq!(kept.len(), MOST_KEPT - 1);
    }

    #[test]
    fn the_manifest_matches_the_published_page() {
        let manifest: Value = serde_json::from_str(include_str!("../plugin.json")).unwrap();
        assert_eq!(manifest["description"], DESCRIPTION);
        assert_eq!(manifest["settings"]["description"], DESCRIPTION);
        let items = manifest["settings"]["items"].as_array().unwrap();
        assert_eq!((items.len(), items[0]["id"].as_str()), (1, Some(DESCRIPTIONS)));
        assert_eq!(manifest["capabilities"], json!(["profiles", "net", "tasks", "settings", "storage"]));
    }
}
