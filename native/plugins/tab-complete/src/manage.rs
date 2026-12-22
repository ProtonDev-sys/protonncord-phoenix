//! Running the language servers and changing which there are: starting one
//! for a block, installing, updating and removing them on threads of their
//! own, and answering the settings page, which [`crate::page`] lays out.

use crate::{
    Shared,
    blocks::Language,
    config::{self, Serving, WIDTHS},
    lock,
    lsp::{Running, Server, Spec},
    page::{Adding, Doing, SUGGESTED, Standing, View, Work, built_in, key_of},
    registry::Package,
    servers::{self, Added, NOT_ALLOWED},
};
use protoncord_phoenix_api::{CONFLICT, DENIED, LogLevel, NOT_FOUND};
use std::{
    collections::HashMap,
    path::Path,
    sync::{Arc, atomic::Ordering},
    time::{Duration, Instant},
};

/// How long a server that could not be used is left alone before a block
/// tries it again.
const TRY_AGAIN: Duration = Duration::from_secs(60);
/// A server that ends sooner than this after it started has something wrong
/// with it, and is left alone for a while.
const SOON: Duration = Duration::from_secs(60);

/// How often it is seen to that the registry is no older than a day.
const KEPT_UP: Duration = Duration::from_secs(60 * 60);

const TOO_MANY: &str = "There are as many servers as there can be. Remove one first";
const NOT_SAVED: &str = "Your servers and languages could not be saved.";

/// What is wrong with a server, and since when.
pub struct Trouble {
    since: Instant,
    tag: &'static str,
    why: String,
}

/// The registry of servers and its search, as the page has them.
#[derive(Default)]
pub struct Finder {
    /// When it was loaded, and what it holds.
    packages: Option<(Instant, Arc<Vec<Package>>)>,
    loading: bool,
    error: Option<String>,
    query: String,
    /// The user's own server as they have typed it so far: the command that
    /// starts it, and the blocks it is for.
    command: String,
    words: String,
    adding: Adding,
}

/// The trouble with a server whose `program` was not found.
fn missing(program: &str) -> Trouble {
    let tag = if servers::part_of(program).is_some() { "Not ready" } else { "Not found" };
    Trouble { since: Instant::now(), tag, why: servers::missing(program) }
}

impl Shared {
    // -----------------------------------------------------------------
    // Servers running.

    /// Whether the PC has the built-in server: the plugin's copy, or its own.
    fn is_here(&self, folder: &Path, server: Server) -> bool {
        servers::installed(folder, server).is_some() || lock(&self.config).found.contains(&server)
    }

    /// The server for blocks in `language` whose fence says `word`, with the
    /// language's ID and file extension as it is to know them.
    pub fn server_for(self: &Arc<Self>, word: &str, language: Language) -> Option<(Arc<Running>, (String, String))> {
        let folder = self.host.data_dir().ok()?;
        let config = self.config();
        let (spec, kind) = match config.serving(word, |server| self.is_here(&folder, server))? {
            Serving::Added(added) => (added.spec(&folder), servers::language_of(word)),
            Serving::BuiltIn(server) => (server.spec(&folder, language), (language.lsp_id().to_owned(), language.extension().to_owned())),
        };
        Some((self.server(spec)?, kind))
    }

    /// The server `spec` starts, started if it is not running.
    fn server(self: &Arc<Self>, spec: Spec) -> Option<Arc<Running>> {
        if matches!(lock(&self.work).get(&spec.key), Some(Work::Now(..))) {
            return None;
        }
        let mut servers = lock(&self.servers);
        if let Some(running) = servers.get(&spec.key) {
            running.touch();
            return Some(Arc::clone(running));
        }
        if lock(&self.trouble).get(&spec.key).is_some_and(|trouble| trouble.since.elapsed() < TRY_AGAIN) {
            return None;
        }
        let start = || {
            let shared = Arc::downgrade(self);
            let changed = move |running: &Running| {
                if let Some(shared) = shared.upgrade() {
                    shared.server_changed(running);
                }
            };
            Running::start(self.host, spec.clone(), Box::new(changed))
        };
        let started = match start() {
            // As many run as may: the one longest unused makes room.
            Err(CONFLICT) => {
                let idle = servers.iter().min_by_key(|(_, running)| running.used()).map(|(key, _)| key.clone());
                if let Some(running) = idle.and_then(|key| servers.remove(&key)) {
                    self.host.log(LogLevel::INFO, &format!("stopped {} to make room", running.spec.name()));
                    running.stop();
                }
                start()
            }
            started => started,
        };
        let running = match started {
            Ok(running) => {
                self.host.log(LogLevel::INFO, &format!("started {}", spec.name()));
                servers.insert(spec.key.clone(), Arc::clone(&running));
                lock(&self.trouble).remove(&spec.key);
                Some(running)
            }
            Err(status) => {
                let trouble = match status {
                    NOT_FOUND => missing(&spec.program),
                    DENIED => Trouble {
                        since: Instant::now(),
                        tag: "Not allowed",
                        why: format!("It is no longer allowed to run {}. Switch it off and on to be asked again", spec.program),
                    },
                    status => Trouble { since: Instant::now(), tag: "Not ready", why: format!("It could not be started (status {status})") },
                };
                if status != NOT_FOUND {
                    self.host.log(LogLevel::WARN, &format!("{} did not start: status {status}", spec.name()));
                }
                lock(&self.trouble).insert(spec.key.clone(), trouble);
                None
            }
        };
        drop(servers);
        if running.is_none()
            && let Some(server) = spec.builtin
        {
            self.found(server, false);
        }
        self.publish();
        running
    }

    /// Notes whether the PC has a copy of `server` that is not the plugin's.
    fn found(&self, server: Server, is_there: bool) {
        let ours = self.host.data_dir().is_ok_and(|folder| servers::installed(&folder, server).is_some());
        let is_there = is_there && !ours;
        let changed = {
            let mut config = lock(&self.config);
            let was = config.found.len();
            config.found.retain(|known| *known != server);
            if is_there {
                config.found.push(server);
            }
            config.found.len() != was
        };
        if changed {
            self.save();
        }
    }

    /// A server is ready, or ended by itself.
    fn server_changed(&self, running: &Running) {
        if !running.is_alive() {
            let mut servers = lock(&self.servers);
            let key = &running.spec.key;
            // One stopped and started again since is another.
            if !servers.get(key).is_some_and(|kept| std::ptr::eq(Arc::as_ptr(kept), running)) {
                return;
            }
            servers.remove(key);
            if !running.was_ready() || running.started().elapsed() < SOON {
                let why = if running.was_ready() { "It stopped soon after it started" } else { "It stopped before it was ready" };
                lock(&self.trouble).insert(key.clone(), Trouble { since: Instant::now(), tag: "Stopped", why: why.into() });
            }
        }
        // One that never was ready may be what stands for a server that is
        // not installed, as rustup's.
        if let Some(server) = running.spec.builtin {
            self.found(server, running.was_ready());
        }
        self.publish();
    }

    /// Stops the server of `key`, to start anew when a block needs it.
    fn stop_server(&self, key: &str) {
        let running = lock(&self.servers).remove(key);
        if let Some(running) = running {
            running.stop();
        }
        lock(&self.trouble).remove(key);
    }

    /// On a thread of its own while the plugin runs: finds the servers the
    /// PC has, and keeps the list of those there are up to date.
    pub fn keep_up(self: Arc<Self>) {
        self.look_around();
        let mut next = Instant::now() + KEPT_UP;
        loop {
            let job = lock(&self.job);
            if self.stopping.load(Ordering::Acquire) {
                return;
            }
            let wait = next.saturating_duration_since(Instant::now());
            if !wait.is_zero() {
                drop(self.woken.wait_timeout(job, wait));
                continue;
            }
            drop(job);
            // Only if it was needed before.
            if lock(&self.finder).packages.is_some() {
                let _ = self.registry();
            }
            next = Instant::now() + KEPT_UP;
        }
    }

    /// Finds the servers the PC has, and, when any came from the registry,
    /// whether there are newer ones.
    fn look_around(&self) {
        let Ok(folder) = self.host.data_dir() else { return };
        for server in Server::ALL {
            if !self.is_here(&folder, server) {
                self.found(server, servers::on_this_pc(self.host, server));
            }
        }
        self.publish();
        let installed = Server::ALL.into_iter().any(|server| servers::installed(&folder, server).is_some());
        if installed || self.config().servers.iter().any(|added| added.package.is_some()) {
            let _ = self.registry();
        }
    }

    // -----------------------------------------------------------------
    // The registry.

    /// The registry, loaded if it is not or is a day old, which can take a
    /// moment.
    fn registry(&self) -> Result<Arc<Vec<Package>>, String> {
        // One thread loads it, for each that waits for it.
        let _loading = lock(&self.fetching);
        {
            let mut finder = lock(&self.finder);
            if let Some((loaded, packages)) = &finder.packages
                && loaded.elapsed() < servers::REGISTRY_FRESH
            {
                return Ok(Arc::clone(packages));
            }
            finder.loading = true;
        }
        self.publish();
        let loaded = servers::registry(self.host).map(Arc::new);
        let result = {
            let mut finder = lock(&self.finder);
            finder.loading = false;
            match loaded {
                Ok(packages) => {
                    finder.error = None;
                    finder.packages = Some((Instant::now(), Arc::clone(&packages)));
                    Ok(packages)
                }
                Err(error) => {
                    self.host.log(LogLevel::WARN, &format!("the list of servers was not loaded: {error}"));
                    finder.error = Some(error.clone());
                    finder.packages.as_ref().map(|(_, packages)| Arc::clone(packages)).ok_or(error)
                }
            }
        };
        self.publish();
        result
    }

    /// Loads the registry for a search, when it is not and did not fail to
    /// be, or is to be tried `again`.
    fn load_registry(self: &Arc<Self>, again: bool) {
        let load = {
            let mut finder = lock(&self.finder);
            let load = !finder.loading && finder.packages.is_none() && (again || finder.error.is_none());
            // It shows as loading from here on.
            finder.loading |= load;
            load
        };
        if load {
            let shared = Arc::clone(self);
            self.spawn("registry", move || {
                let _ = shared.registry();
            });
        }
    }

    // -----------------------------------------------------------------
    // Installing and removing.

    fn spawn(&self, name: &str, work: impl FnOnce() + Send + 'static) {
        if std::thread::Builder::new().name(format!("tab-complete-{name}")).spawn(work).is_err() {
            self.host.log(LogLevel::WARN, &format!("the {name} thread did not start"));
        }
    }

    /// Notes that the server of `key` is worked on, unless it already is.
    fn begin(&self, key: &str, doing: Doing) -> bool {
        let mut work = lock(&self.work);
        if matches!(work.get(key), Some(Work::Now(..))) {
            return false;
        }
        work.insert(key.to_owned(), Work::Now(doing, String::new()));
        true
    }

    /// Notes how work on the server of `key` ended.
    fn end(&self, key: &str, name: &str, doing: Doing, ended: Result<(), String>) {
        let mut work = lock(&self.work);
        match ended {
            Ok(()) => {
                self.host.log(LogLevel::INFO, &format!("{} {name}", if doing == Doing::Removing { "removed" } else { "installed" }));
                work.remove(key);
            }
            // They said no, and need not be told that they did.
            Err(why) if why == NOT_ALLOWED => {
                work.remove(key);
            }
            Err(why) => {
                self.host.log(LogLevel::WARN, &format!("{name} was not {}: {why}", if doing == Doing::Removing { "removed" } else { "installed" }));
                work.insert(key.to_owned(), Work::Failed(doing, why));
            }
        }
        drop(work);
        self.publish();
    }

    /// Installs or updates the server the registry calls `name`, on a thread
    /// of its own, which first asks the user to allow what it runs.
    fn install(self: &Arc<Self>, name: String) {
        let key = key_of(&name);
        let there = match built_in(&name) {
            Some(server) => self.host.data_dir().is_ok_and(|folder| servers::installed(&folder, server).is_some()),
            None => self.config().servers.iter().any(|added| added.name == name),
        };
        let doing = if there { Doing::Updating } else { Doing::Installing };
        if !self.begin(&key, doing) {
            return;
        }
        let shared = Arc::clone(self);
        self.spawn("install", move || {
            let told = |what: &str| {
                lock(&shared.work).insert(key.clone(), Work::Now(doing, what.to_owned()));
                shared.publish();
            };
            let ended = shared.install_now(&name, &key, &told);
            shared.end(&key, &name, doing, ended);
        });
    }

    /// Installs the server `name`, whose key is `key`, telling how it goes.
    fn install_now(&self, name: &str, key: &str, told: &dyn Fn(&str)) -> Result<(), String> {
        let host = self.host;
        let (olds, others): (Vec<Added>, Vec<Added>) = self.config().servers.into_iter().partition(|added| added.name == name);
        let old = olds.first();
        // What is allowed for one that is then not installed is given back.
        let mut allowed = Vec::new();
        // What a suggested server needs is known without the registry, and
        // asked for before it is loaded: the click that lets the plugin ask
        // counts for a few seconds only.
        if let Some((_, _, _, entries)) = SUGGESTED.iter().find(|(suggested, _, _, entries)| *suggested == name && !entries.is_empty()) {
            told("Waiting for you to allow it");
            allowed = entries.iter().map(|entry| (*entry).to_owned()).collect();
            servers::allow(host, &allowed, &servers::to_install(name))?;
        }
        let ended = self.install_from_registry(name, key, old, &others, &mut allowed, told);
        if ended.as_ref().is_err_and(|why| why != NOT_ALLOWED) && old.is_none() && built_in(name).is_none() {
            servers::give_back(host, &allowed, &others);
        }
        ended
    }

    /// Installs the server `name` as the registry has it, in place of `old`.
    /// `allowed` is what is asked for it.
    fn install_from_registry(
        &self,
        name: &str,
        key: &str,
        old: Option<&Added>,
        others: &[Added],
        allowed: &mut Vec<String>,
        told: &dyn Fn(&str),
    ) -> Result<(), String> {
        let host = self.host;
        if lock(&self.finder).packages.is_none() {
            told("Loading the list of servers");
        }
        let packages = self.registry()?;
        let package = packages.iter().find(|package| package.name == name).ok_or("It is no longer in the list of servers")?;
        let plan = package.plan.clone()?;
        if old.is_none() && others.len() >= config::MOST_SERVERS {
            return Err(TOO_MANY.into());
        }
        if let Some(other) = others.iter().find(|other| other.home.as_ref() == Some(&plan.home)) {
            return Err(format!("{} is installed as {} too. Remove that first", other.name, plan.home));
        }
        // An update has its files in use.
        self.stop_server(key);
        if let Some(server) = built_in(name) {
            let roblox = self.config().setup(Language::Luau).roblox;
            servers::install_built_in(host, server, package, roblox, told)?;
            self.found(server, false);
            return Ok(());
        }
        *allowed = plan.entries();
        let mut added = servers::install(host, package, told)?;
        {
            let mut config = lock(&self.config);
            added.words = config.all_names(&added.words);
            added.first_words.clone_from(&added.words);
            config.add(match old {
                Some(old) => added.in_place_of(old),
                None => added,
            });
        }
        self.save();
        Ok(())
    }

    /// Takes the server of `key` away, on a thread of its own: its process
    /// may take a moment to end before its files can go.
    fn remove(self: &Arc<Self>, key: String) {
        let added = self.config().servers.into_iter().find(|added| added.key() == key);
        let server = Server::named(&key);
        if (added.is_none() && server.is_none()) || !self.begin(&key, Doing::Removing) {
            return;
        }
        let shared = Arc::clone(self);
        self.spawn("remove", move || {
            shared.stop_server(&key);
            let (name, ended) = match (added, server) {
                (Some(added), _) => {
                    let others: Vec<Added> = shared.config().servers.into_iter().filter(|other| other.name != added.name).collect();
                    let ended = servers::remove(shared.host, &added, &others);
                    if ended.is_ok() {
                        lock(&shared.config).servers.retain(|kept| kept.name != added.name);
                        shared.save();
                    }
                    (added.name, ended)
                }
                (None, Some(server)) => {
                    let ended = servers::remove_built_in(shared.host, server);
                    // The PC may have a copy of its own.
                    if ended.is_ok() {
                        shared.found(server, servers::on_this_pc(shared.host, server));
                    }
                    (key.clone(), ended)
                }
                (None, None) => return,
            };
            shared.end(&key, &name, Doing::Removing, ended);
        });
    }

    /// Adds the user's own server from what they typed, on a thread of its
    /// own, which asks them to allow it.
    fn add_own(self: &Arc<Self>) {
        let typed = |id: &str| self.options.settings().input_text(id, 0).unwrap_or_default();
        let (command, words) = {
            let mut finder = lock(&self.finder);
            if finder.adding == Adding::Now {
                return;
            }
            // As they are now: one may not have been left yet.
            (finder.command, finder.words) = (typed("own.command"), typed("own.words"));
            finder.adding = if self.config().servers.len() < config::MOST_SERVERS { Adding::Now } else { Adding::Failed(TOO_MANY.into()) };
            if finder.adding != Adding::Now {
                return;
            }
            (finder.command.clone(), config::words(&finder.words))
        };
        let shared = Arc::clone(self);
        self.spawn("add", move || {
            let mut added = false;
            let adding = match servers::own(shared.host, &command, &words) {
                Ok(mut own) => {
                    // One of the registry's of the same name stays another.
                    if shared.config().servers.iter().any(|kept| kept.name == own.name && kept.package.is_some()) {
                        own.name.push_str("-own");
                    }
                    shared.stop_server(&own.key());
                    shared.host.log(LogLevel::INFO, &format!("added {}", own.name));
                    lock(&shared.config).add(own);
                    shared.save();
                    added = true;
                    Adding::Idle
                }
                Err(why) if why == NOT_ALLOWED => Adding::Idle,
                Err(why) => Adding::Failed(why),
            };
            {
                let mut finder = lock(&shared.finder);
                if added {
                    finder.command.clear();
                    finder.words.clear();
                }
                finder.adding = adding;
            }
            shared.publish();
        });
    }

    // -----------------------------------------------------------------
    // The settings page.

    /// Publishes the page as things stand.
    pub fn publish(&self) {
        // One at a time, so that the last published is how they stand last.
        let _publishing = lock(&self.publishing);
        let config = self.config();
        let folder = self.host.data_dir().ok();
        let ours: Vec<(Server, String)> = Server::ALL
            .into_iter()
            .filter_map(|server| Some((server, servers::installed(folder.as_deref()?, server)?)))
            .collect();
        let mut standing: HashMap<String, Standing> =
            lock(&self.trouble).iter().map(|(key, trouble)| (key.clone(), Standing::Trouble(trouble.tag, trouble.why.clone()))).collect();
        for (key, running) in lock(&self.servers).iter() {
            standing.insert(key.clone(), if running.is_ready() { Standing::Running } else { Standing::Starting });
        }
        let work = lock(&self.work).clone();
        let picked = *lock(&self.picked);
        let rows = {
            let finder = lock(&self.finder);
            let view = View {
                config: &config,
                picked,
                ours: &ours,
                standing: &standing,
                work: &work,
                packages: finder.packages.as_ref().map_or(&[], |(_, packages)| packages.as_slice()),
                loading: finder.loading,
                error: finder.error.as_deref(),
                query: &finder.query,
                own: (&finder.command, &finder.words),
                adding: &finder.adding,
            };
            view.rows()
        };
        if let Err(status) = self.options.set_extra(rows) {
            self.host.log(LogLevel::WARN, &format!("the settings page was not taken: status {status}"));
        }
    }

    /// Keeps the languages' settings and the servers.
    pub fn save(&self) {
        let json = self.config().json().to_string();
        let saved = self.host.storage().and_then(|storage| {
            let mut write = storage.begin_write(crate::STORE)?;
            write.put(b"languages", json.as_bytes())?;
            write.commit()
        });
        if saved.is_err() {
            self.options.set_notice(NOT_SAVED);
        }
    }

    /// Changes the added server of `key`, which starts again as it is then.
    fn change_added(&self, key: &str, change: impl FnOnce(&mut Added)) -> bool {
        {
            let mut config = lock(&self.config);
            let Some(added) = config.servers.iter_mut().find(|added| added.key() == key) else { return false };
            change(added);
        }
        self.stop_server(key);
        true
    }

    /// Switches the server of `key` on or off.
    fn use_server(self: &Arc<Self>, key: &str, on: bool) -> bool {
        lock(&self.work).remove(key);
        if let Some(server) = Server::named(key) {
            lock(&self.config).use_server(server, on);
            self.stop_server(key);
            return true;
        }
        let Some(added) = self.config().servers.into_iter().find(|added| added.key() == key) else { return false };
        // What it runs may have been taken back since, on the plugin's
        // permissions.
        if on {
            let shared = Arc::clone(self);
            self.spawn("allow", move || {
                let _ = servers::allow(shared.host, &added.entries, &format!("To use {} in code blocks", added.name));
            });
        }
        self.change_added(key, |added| added.on = on)
    }

    /// A row of the page was used. Runs on a thread of the host's that may
    /// wait.
    pub fn setting(self: &Arc<Self>, id: &str, value: u8) {
        let picked = *lock(&self.picked);
        let typed = || self.options.settings().input_text(id, 0).ok();
        let on = value != 0;
        // Whether there is something to keep.
        let changed = match id.split_once('.').unwrap_or((id, "")) {
            ("lang", "") => {
                if let Some(language) = Language::ALL.get(usize::from(value)) {
                    *lock(&self.picked) = *language;
                }
                false
            }
            ("lang", "on") => {
                lock(&self.config).setup_mut(picked).on = on;
                true
            }
            ("lang", "end") => {
                lock(&self.config).setup_mut(picked).close_end = on;
                true
            }
            ("lang", "width") => WIDTHS.get(usize::from(value)).is_some_and(|width| {
                lock(&self.config).setup_mut(picked).width = *width;
                true
            }),
            ("lang", "words") => typed().is_some_and(|typed| {
                let mut words = config::words(&typed);
                // Emptied, they are as they were at first.
                if words.is_empty() {
                    words = config::words(picked.default_words());
                }
                lock(&self.config).setup_mut(picked).words = words;
                true
            }),
            ("on", key) => self.use_server(key, on),
            ("words", key) => typed().is_some_and(|typed| {
                self.change_added(key, |added| {
                    added.words = config::words(&typed);
                    if added.words.is_empty() {
                        added.words.clone_from(&added.first_words);
                    }
                })
            }),
            ("args", key) => typed().is_some_and(|typed| self.change_added(key, |added| added.arguments = servers::split(&typed))),
            ("update", key) => {
                self.install(key.strip_prefix("added:").unwrap_or(key).to_owned());
                false
            }
            ("get", name) => {
                self.install(name.to_owned());
                false
            }
            ("remove", key) => {
                self.remove(key.to_owned());
                false
            }
            ("find", "") => {
                let query = typed().unwrap_or_default().trim().chars().take(80).collect::<String>();
                if !query.is_empty() {
                    self.load_registry(false);
                }
                lock(&self.finder).query = query;
                false
            }
            ("reload", "") => {
                self.load_registry(true);
                false
            }
            ("own", "add") => {
                self.add_own();
                false
            }
            ("own", "command" | "words") => {
                if let Some(typed) = typed() {
                    let mut finder = lock(&self.finder);
                    *(if id == "own.command" { &mut finder.command } else { &mut finder.words }) = typed;
                }
                false
            }
            _ => {
                if self.options.handle(id, value).is_err() {
                    self.options.set_notice("That could not be saved.");
                }
                false
            }
        };
        if changed {
            self.save();
        }
        self.publish();
    }
}
