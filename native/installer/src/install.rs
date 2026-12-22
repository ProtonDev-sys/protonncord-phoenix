//! Puts a payload where ProtonnCord runs from, and takes it away again.
//!
//! The runtime goes into a folder named by a digest of its files, under
//! `%LOCALAPPDATA%\ProtonnCord\runtime`, so a new version never replaces a
//! file a running Discord has loaded. `runtime\current` names the folder in
//! use and `runtime\route` holds the launcher Windows starts Discord
//! through: the one thing that needs an administrator, once, since neither
//! moves when the runtime does. Plugins and themes go to
//! `%APPDATA%\ProtonnCord`, where the user's own are. An install happens
//! whole or not at all (`batch.rs`), and the runtime it replaces is kept in
//! case the new one's files are damaged later.

mod batch;

use crate::payload::{Payload, digest, digest_more};
use batch::Batch;
use serde_json::{Map, Value};
use std::{
    collections::HashSet,
    fs, io,
    os::windows::process::CommandExt,
    path::{Path, PathBuf},
    process::Command,
    time::Duration,
};

const CREATE_NO_WINDOW: u32 = 0x0800_0000;
/// The launcher Windows starts Discord through, in `runtime\route`.
const LAUNCHER: &str = "protoncordw.exe";
/// The console tool of a runtime, which sets the route up.
const TOOL: &str = "protoncord.exe";
/// The library a runtime is: what the launcher loads into Discord.
const HOST: &str = "protoncord_phoenix_host.dll";
/// What a runtime has at least.
const NEEDED: [&str; 4] = [TOOL, LAUNCHER, HOST, "protoncord-plugin.exe"];
/// The setup program's own copy, which uninstalls.
pub const SETUP: &str = "ProtonnCord-Setup.exe";

/// Where ProtonnCord is installed for one user.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Places {
    /// `%APPDATA%\ProtonnCord`: plugins, themes, their data, logs. Shared
    /// with other ProtonnCord clients, so never removed whole.
    pub home: PathBuf,
    /// `%LOCALAPPDATA%\ProtonnCord`: the runtime and what is downloaded.
    pub local: PathBuf,
    /// Discord Phoenix itself.
    pub phoenix: PathBuf,
}

/// The Discord Phoenix installed under `local` (`%LOCALAPPDATA%`): the
/// build Discord's own launcher starts, else the standalone build. When
/// there is none yet, where the standalone build would be.
pub fn phoenix_in(local: &Path) -> PathBuf {
    protoncord_hook::location::installed_in(local)
        .unwrap_or_else(|| local.join("DiscordPhoenix").join("app").join("Discord.exe"))
}

impl Places {
    /// Where this user's are.
    pub fn standard() -> Result<Self, String> {
        let known = |variable: &str| {
            std::env::var_os(variable).map(PathBuf::from).ok_or_else(|| format!("{variable} is not set"))
        };
        let local = known("LOCALAPPDATA")?;
        Ok(Self {
            home: known("APPDATA")?.join("ProtonnCord"),
            phoenix: phoenix_in(&local),
            local: local.join("ProtonnCord"),
        })
    }

    pub fn runtime(&self) -> PathBuf {
        self.local.join("runtime")
    }

    fn current(&self) -> PathBuf {
        self.runtime().join("current")
    }

    /// Names the runtime that was in use before, as `current` does.
    fn previous(&self) -> PathBuf {
        self.runtime().join("previous")
    }

    fn route(&self) -> PathBuf {
        self.runtime().join("route").join(LAUNCHER)
    }

    /// The folder of the runtime in use, if one is installed this way.
    pub fn installed(&self) -> Option<PathBuf> {
        let name = fs::read_to_string(self.current()).ok()?;
        let name = name.trim();
        runtime_name(name).then(|| self.runtime().join(name)).filter(|folder| folder.join(TOOL).is_file())
    }

    /// The version that is installed, if one is.
    pub fn version(&self) -> Option<String> {
        let version = fs::read_to_string(self.installed()?.join("version")).ok()?;
        Some(version.trim().to_owned()).filter(|version| !version.is_empty())
    }
}

/// What to do about the route Windows starts Discord through.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Route {
    /// Nothing: where a test installs to has no Discord.
    Leave,
    /// Set it if that needs no administrator, and fail otherwise: an
    /// update, which must never ask.
    Quiet,
    /// Set it, asking for an administrator if Windows wants one.
    Ask,
}

/// How a payload is installed.
#[derive(Clone, Copy, Debug)]
pub struct Options {
    pub route: Route,
    /// Whether what the bundled plugins ask for counts as approved. A
    /// developer installing a build says so; someone running the setup
    /// program is shown each plugin's permissions when they turn it on.
    pub approve: bool,
}

fn told(what: &str, path: &Path, error: impl std::fmt::Display) -> String {
    format!("cannot {what} {}: {error}", path.display())
}

/// Puts the files of `payload`'s runtime in their folder and returns it.
/// Nothing uses them until `current` names it.
fn runtime_files(payload: &Payload, places: &Places) -> Result<PathBuf, String> {
    let files = payload.runtime();
    for needed in NEEDED {
        if !files.iter().any(|(name, _)| *name == needed) {
            return Err(format!("this setup program has no {needed}"));
        }
    }
    let mut hash = digest(payload.version.as_bytes());
    for (name, bytes) in &files {
        hash = digest_more(hash, name.as_bytes());
        hash = digest_more(hash, &(bytes.len() as u64).to_le_bytes());
        hash = digest_more(hash, bytes);
    }
    let name = format!("{hash:016x}");
    let folder = places.runtime().join(&name);
    let mut staged = Batch::default();
    for (file, bytes) in files {
        staged.add(&folder.join(file), bytes, false);
    }
    staged.add(&folder.join("version"), payload.version.as_bytes(), false);
    staged.commit(|| Ok(()))?;
    Ok(folder)
}

/// Does ahead what an update can have done while Discord still runs: puts
/// the runtime's files where they go, without using them yet, and has it
/// look at the Discord installed, so that the first start with this version
/// need not. Installing it later finds both done.
pub fn prepare(payload: &Payload, places: &Places) -> Result<(), String> {
    let folder = {
        let _lock = installation_lock(places)?;
        runtime_files(payload, places)?
    };
    let looked = look_ahead(&folder, places)?.wait().map_err(|error| error.to_string())?;
    looked.success().then_some(()).ok_or_else(|| "Discord could not be looked at ahead of its next start".into())
}

/// Starts the runtime in `folder` looking at the Discord installed. It
/// takes about a second, and nothing depends on it.
pub fn look_ahead(folder: &Path, places: &Places) -> Result<std::process::Child, String> {
    let tool = folder.join(TOOL);
    Command::new(&tool)
        .arg("--prepare")
        .args([&folder.join(HOST), &places.phoenix])
        .creation_flags(CREATE_NO_WINDOW)
        .spawn()
        .map_err(|error| told("start", &tool, error))
}

fn object(text: &[u8], what: &str) -> Result<Map<String, Value>, String> {
    let text = std::str::from_utf8(text).map_err(|_| format!("{what} is not text"))?;
    match serde_json::from_str(text.strip_prefix('\u{feff}').unwrap_or(text)) {
        Ok(Value::Object(manifest)) => Ok(manifest),
        _ => Err(format!("{what} is not a JSON object")),
    }
}

/// Installs one plugin into `plugins\<id>`: its manifest, its library and
/// the programs its manifest says come with it, as `files` has them by
/// name. Whether the user had it switched on is kept. The library is
/// written before the manifest, so a running host never sees a manifest
/// that names a library that is not there.
pub fn plugin(files: &[(&str, &[u8])], plugins: &Path, approve: bool) -> Result<PathBuf, String> {
    let mut batch = Batch::default();
    let staged = stage_plugin(&mut batch, files, plugins, approve)?;
    batch.commit(|| Ok(()))?;
    staged.replace_older();
    Ok(staged.folder)
}

/// A plugin whose files are in a [`Batch`].
struct Staged {
    id: String,
    folder: PathBuf,
    library: String,
}

impl Staged {
    /// Once it is installed: takes away what earlier versions of it left.
    /// None of it is used any more, so what cannot be removed only stays.
    fn replace_older(&self) {
        // A plugin renamed since it was installed is the same plugin: what
        // the user allowed it is the new one's, and the old folder goes. Its
        // data is moved by the host, once nothing has it open, which gives
        // it what the user allowed too if that cannot be done here.
        let plugins = self.folder.parent().expect("a plugin is in the plugins folder");
        for old in protoncord_sandbox::grants::former_ids(&self.id) {
            if let Some(home) = plugins.parent() {
                let _ = protoncord_sandbox::grants::adopt(&home.join("data"), old, &self.id);
            }
            let _ = fs::remove_dir_all(plugins.join(old));
        }
        // Earlier versions installed libraries under names with a digest.
        let stem = format!("{}-", self.library.trim_end_matches(".dll"));
        for entry in fs::read_dir(&self.folder).into_iter().flatten().flatten() {
            let name = entry.file_name().to_string_lossy().into_owned();
            if name.starts_with(&stem) && name.ends_with(".dll") {
                let _ = fs::remove_file(entry.path());
            }
        }
    }
}

/// Whether the user has the plugin in `folder` switched on. `None` when it
/// is not there, or its manifest is damaged: the new one mends that, and is
/// on or off as it comes. One that cannot be read now is an error, since
/// what it says would be lost.
fn switched_on(folder: &Path) -> Result<Option<bool>, String> {
    let path = folder.join("plugin.json");
    let text = match fs::read(&path) {
        Ok(text) => text,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(told("read", &path, error)),
    };
    // A manifest without the switch is one that is on.
    Ok(object(&text, "").ok().and_then(|manifest| manifest.get("enabled").map_or(Some(true), Value::as_bool)))
}

/// Adds the files [`plugin`] installs to `batch`.
fn stage_plugin<'a>(batch: &mut Batch<'a>, files: &[(&str, &'a [u8])], plugins: &Path, approve: bool) -> Result<Staged, String> {
    let file = |name: &str| files.iter().find(|(file, _)| *file == name).map(|(_, bytes)| *bytes);
    let manifest_bytes = file("plugin.json").ok_or("a plugin has no plugin.json")?;
    let mut manifest = object(manifest_bytes, "plugin.json")?;
    let field = |name: &str| {
        manifest.get(name).and_then(Value::as_str).map(str::to_owned).ok_or_else(|| format!("a plugin's manifest has no {name}"))
    };
    let (id, library) = (field("id")?, field("library")?);
    let plain = |name: &str| {
        !name.is_empty()
            && !name.starts_with('.')
            && !name.ends_with('.')
            && name.bytes().all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'-' | b'_'))
    };
    if !plain(&id) || !plain(&library) || library.eq_ignore_ascii_case("plugin.json") {
        return Err(format!("the plugin {id:?} is not named as a plugin is"));
    }
    let bytes = file(&library).ok_or_else(|| format!("the plugin {id} came without {library}"))?;
    let destination = plugins.join(&id);
    // A plugin renamed since it was installed is on if it was.
    let mut enabled = switched_on(&destination)?;
    for old in protoncord_sandbox::grants::former_ids(&id) {
        if enabled.is_none() {
            enabled = switched_on(&plugins.join(old))?;
        }
    }
    if let Some(enabled) = enabled {
        manifest.insert("enabled".into(), enabled.into());
    }
    batch.add(&destination.join(&library), bytes, false);
    // What comes with it for something else to run, which may be running.
    let mut used = HashSet::from([library.to_ascii_lowercase(), "plugin.json".to_owned()]);
    if let Some(programs) = manifest.get("programs") {
        let programs = programs.as_array().ok_or_else(|| format!("invalid program list for {id}"))?;
        for program in programs {
            let program = program.as_str().ok_or_else(|| format!("invalid program for {id}"))?;
            if !plain(program) || !used.insert(program.to_ascii_lowercase()) {
                return Err(format!("the plugin {id} names a program {program:?} that is not named as one is"));
            }
            let bytes = file(program).ok_or_else(|| format!("the plugin {id} came without {program}"))?;
            batch.add(&destination.join(program), bytes, true);
        }
    }
    if approve {
        let data = plugins.parent().ok_or("the plugins folder has no parent")?.join("data");
        for old in protoncord_sandbox::grants::former_ids(&id) {
            protoncord_sandbox::grants::adopt(&data, old, &id).map_err(|error| format!("cannot give {id} what {old} was allowed: {error}"))?;
        }
        let text = String::from_utf8_lossy(manifest_bytes);
        protoncord_sandbox::grants::approve_manifest_text(&data, &text)
            .map_err(|error| format!("cannot approve {id}: {error}"))?;
    }
    let mut text = serde_json::to_string_pretty(&Value::Object(manifest)).map_err(|error| error.to_string())?;
    text.push('\n');
    batch.add(&destination.join("plugin.json"), text.into_bytes(), false);
    Ok(Staged { id, folder: destination, library })
}

/// The themes the user removed on the Themes page, which keeps their
/// names in this file of the themes folder, one a line.
const REMOVED_THEMES: &str = ".removed";

/// Whether the user removed the theme `name`, going by the list `removed`.
fn was_removed(removed: &str, name: &str) -> bool {
    removed.lines().any(|line| line.trim() == name)
}

/// Adds the example themes that are not there. One the user has, and
/// whatever they changed in it, is left as it is; one they removed stays
/// removed.
fn themes<'a>(batch: &mut Batch<'a>, payload: &'a Payload, places: &Places) -> Result<(), String> {
    let path = places.home.join("themes").join(REMOVED_THEMES);
    let removed = match fs::read_to_string(&path) {
        Ok(text) => text,
        Err(error) if error.kind() == io::ErrorKind::NotFound => String::new(),
        Err(error) => return Err(told("read", &path, error)),
    };
    for (name, files) in payload.folders("themes") {
        let folder = places.home.join("themes").join(name);
        if folder.exists() || was_removed(&removed, name) {
            continue;
        }
        for (file, bytes) in files {
            batch.add(&folder.join(file), bytes, false);
        }
    }
    Ok(())
}

/// Runs a runtime's console tool without a window, to the end.
fn tool(runtime: &Path, arguments: &[&std::ffi::OsStr]) -> Result<bool, String> {
    let tool = runtime.join(TOOL);
    Command::new(&tool)
        .args(arguments)
        .creation_flags(CREATE_NO_WINDOW)
        .status()
        .map(|status| status.success())
        .map_err(|error| told("start", &tool, error))
}

fn set_route(runtime: &Path, places: &Places, route: Route) -> Result<(), String> {
    if route == Route::Leave {
        return Ok(());
    }
    if !places.phoenix.is_file() {
        return Err("Discord Phoenix is not installed. Install it, start it once, then run this again.".into());
    }
    let (launcher, current) = (places.route(), places.current());
    let mut arguments: Vec<&std::ffi::OsStr> = vec![
        "install-route".as_ref(),
        "--phoenix".as_ref(),
        places.phoenix.as_ref(),
        "--launcher".as_ref(),
        launcher.as_ref(),
        "--host".as_ref(),
        current.as_ref(),
    ];
    if route == Route::Quiet {
        arguments.push("--no-elevate".as_ref());
    }
    if tool(runtime, &arguments)? {
        Ok(())
    } else {
        Err("Windows did not allow ProtonnCord to be started with Discord. Nothing else was changed.".into())
    }
}

/// Removes the runtimes that are neither `current` nor `previous`, which
/// the launcher uses when `current` is damaged. One a running Discord has
/// loaded cannot be removed and is left for the next install.
fn remove_old_runtimes(places: &Places, current: &Path, previous: Option<&Path>) {
    for entry in fs::read_dir(places.runtime()).into_iter().flatten().flatten() {
        let path = entry.path();
        let ours = path.is_dir() && entry.file_name().to_str().is_some_and(runtime_name);
        if ours && path != current && Some(path.as_path()) != previous {
            let _ = fs::remove_dir_all(path);
        }
    }
}

/// A runtime's folder is named by a digest of its files.
fn runtime_name(name: &str) -> bool {
    name.len() == 16 && name.bytes().all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
}

fn complete(runtime: &Path) -> bool {
    NEEDED.iter().all(|name| runtime.join(name).is_file())
}

/// The runtime in use before the one that is, if it is still whole.
fn previous_runtime(places: &Places) -> Option<PathBuf> {
    let name = fs::read_to_string(places.previous()).ok()?;
    let name = name.trim();
    runtime_name(name).then(|| places.runtime().join(name)).filter(|runtime| complete(runtime))
}

/// Held by whoever installs or removes something: another setup program
/// waits for it, as when Discord starts, and installs an update, while the
/// one it had running still prepares it.
fn installation_lock(places: &Places) -> Result<fs::File, String> {
    const LONGEST: Duration = Duration::from_secs(if cfg!(test) { 0 } else { 30 });
    fs::create_dir_all(&places.local).map_err(|error| told("create", &places.local, error))?;
    let path = places.local.join("install.lock");
    protoncord_update::lock(&path, LONGEST).map_err(|error| match error.kind() {
        io::ErrorKind::TimedOut => "ProtonnCord is already being installed".to_owned(),
        _ => told("lock", &path, error),
    })
}

/// Installs `payload`: the runtime, the plugins and themes, then the route
/// to it. All of it or, on an error, nothing. Returns the runtime's folder.
/// A Discord that is running keeps the runtime it has until it is started
/// again.
pub fn apply(payload: &Payload, places: &Places, options: Options) -> Result<PathBuf, String> {
    install(payload, places, options, options.route == Route::Quiet)
}

/// [`apply`] with nobody to ask: never puts an older version over a newer.
pub fn unattended(payload: &Payload, places: &Places, route: Route) -> Result<PathBuf, String> {
    install(payload, places, Options { route, approve: false }, true)
}

fn install(payload: &Payload, places: &Places, options: Options, only_newer: bool) -> Result<PathBuf, String> {
    let _lock = installation_lock(places)?;
    if only_newer {
        let version = protoncord_update::version;
        let ours = version(&payload.version).ok_or_else(|| format!("{:?} is not a version", payload.version))?;
        if let Some(installed) = places.version()
            && version(&installed).is_some_and(|installed| installed > ours)
        {
            return Err(format!("ProtonnCord {installed} is installed, which is newer than {}", payload.version));
        }
    }
    let previous = places.installed();
    let folder = runtime_files(payload, places)?;
    let mut batch = Batch::default();
    let plugins = places.home.join("plugins");
    let mut staged: Vec<Staged> = Vec::new();
    for (_, files) in payload.folders("plugins") {
        let files: Vec<(&str, &[u8])> = files.into_iter().collect();
        let plugin = stage_plugin(&mut batch, &files, &plugins, options.approve)?;
        if staged.iter().any(|other| other.id.eq_ignore_ascii_case(&plugin.id)) {
            return Err(format!("this setup program has the plugin {} twice", plugin.id));
        }
        staged.push(plugin);
    }
    themes(&mut batch, payload, places)?;
    let launcher = payload.runtime().into_iter().find(|(name, _)| *name == LAUNCHER).expect("checked above").1;
    batch.add(&places.route(), launcher, true);
    let name = |runtime: &Path| runtime.file_name().expect("a runtime's folder is named").as_encoded_bytes().to_vec();
    let previous = previous.filter(|old| *old != folder && complete(old)).or_else(|| previous_runtime(places));
    if let Some(previous) = &previous {
        batch.add(&places.previous(), name(previous), false);
    }
    // Last, once everything it names is there.
    batch.add(&places.current(), name(&folder), false);
    // Without the route nothing would start what was just installed.
    batch.commit(|| set_route(&folder, places, options.route))?;
    staged.iter().for_each(Staged::replace_older);
    remove_old_runtimes(places, &folder, previous.as_deref());
    Ok(folder)
}

/// Whether a Discord Phoenix is running from where it is installed.
pub fn running(places: &Places) -> bool {
    crate::process::running(&places.phoenix)
}

/// Closes Discord if it is running and starts it, through the route as it
/// now is.
pub fn restart(places: &Places) -> Result<(), String> {
    let launcher = places.route();
    Command::new(&launcher)
        .args(["--restart", "0"])
        .arg(&places.phoenix)
        .spawn()
        .map(drop)
        .map_err(|error| told("start", &launcher, error))
}

/// Takes ProtonnCord away: the route, then the runtime and what was
/// downloaded. Plugins, themes and their data are the user's and stay
/// unless `everything`; the folder they are in is shared with other
/// ProtonnCord clients and always stays. A Discord that is running is
/// closed first when `close`, since it holds the runtime's files open, and
/// started again without ProtonnCord.
pub fn remove(places: &Places, route: Route, everything: bool, close: bool) -> Result<(), String> {
    let _lock = installation_lock(places)?;
    if route != Route::Leave
        && let Some(runtime) = places.installed()
    {
        let mut arguments: Vec<&std::ffi::OsStr> =
            vec!["uninstall-route".as_ref(), "--phoenix".as_ref(), places.phoenix.as_ref()];
        if route == Route::Quiet {
            arguments.push("--no-elevate".as_ref());
        }
        if !tool(&runtime, &arguments)? {
            return Err("Windows did not allow ProtonnCord to be taken out of Discord's start. Nothing was removed.".into());
        }
        if close && running(places) {
            // Started again plainly: the route is gone.
            let launcher = places.route();
            let status = Command::new(&launcher)
                .args(["--restart", "0"])
                .arg(&places.phoenix)
                .creation_flags(CREATE_NO_WINDOW)
                .status()
                .map_err(|error| told("start", &launcher, error))?;
            if !status.success() {
                return Err("Discord could not be closed. Quit it from the tray icon, then uninstall again.".into());
            }
        }
    }
    let mut left = Vec::new();
    let mut folders = vec![places.runtime(), places.local.join("updates")];
    if everything {
        folders.extend(["plugins", "themes", "data", "logs"].map(|folder| places.home.join(folder)));
    }
    for folder in folders {
        if folder.exists() && fs::remove_dir_all(&folder).is_err() {
            left.push(folder);
        }
    }
    match left.first() {
        None => Ok(()),
        Some(folder) => Err(format!(
            "ProtonnCord no longer starts with Discord, but {} is in use and was left. Quit Discord and remove it.",
            folder.display()
        )),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn places(name: &str) -> Places {
        let root = std::env::temp_dir().join(format!("protoncord-install-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        Places {
            home: root.join("Roaming").join("ProtonnCord"),
            local: root.join("Local").join("ProtonnCord"),
            phoenix: root.join("Local").join("DiscordPhoenix").join("app").join("Discord.exe"),
        }
    }

    fn payload(version: &str) -> Payload {
        let manifest = r#"{"id":"example.plugin","name":"Example","version":"1","library":"example.dll","abi_major":1,"min_abi_minor":0,
            "enabled":false,"capabilities":["net"],"permissions":{"messages":["read"],"net":["example.com"]}}"#;
        Payload {
            version: version.into(),
            files: vec![
                ("runtime/protoncord.exe".into(), format!("tool {version}").into_bytes()),
                ("runtime/protoncordw.exe".into(), format!("launcher {version}").into_bytes()),
                ("runtime/protoncord_phoenix_host.dll".into(), format!("host {version}").into_bytes()),
                ("runtime/protoncord-plugin.exe".into(), b"runner".to_vec()),
                ("plugins/example/plugin.json".into(), manifest.as_bytes().to_vec()),
                ("plugins/example/example.dll".into(), format!("plugin {version}").into_bytes()),
                ("themes/aurora/theme.json".into(), b"{\"name\":\"Aurora\"}".to_vec()),
            ],
        }
    }

    fn clean(places: &Places) {
        fs::remove_dir_all(places.local.parent().unwrap().parent().unwrap()).unwrap();
    }

    const QUIETLY: Options = Options { route: Route::Leave, approve: false };

    /// Exercise two complete published packages without launching a program,
    /// registering an installation or touching the real settings folders.
    #[test]
    #[ignore = "needs two downloaded release directories"]
    fn upgrade_signed_packages_offline() {
        use protoncord_update::{Ready, KEY, key, version};
        let load = |variable: &str| {
            let folder = PathBuf::from(std::env::var_os(variable).expect("release folder"));
            let (_, release) = Ready::new(
                fs::read(folder.join("update.json")).unwrap(),
                fs::read(folder.join("update.json.sig")).unwrap(),
                &key(KEY).unwrap(),
            ).unwrap();
            let path = folder.join(SETUP);
            let _verified = release.verified_file(&path).unwrap();
            let payload = Payload::unpack(&fs::read(path).unwrap()).unwrap().unwrap();
            assert_eq!(payload.version, release.version);
            payload
        };
        let places = places("signed-pair");
        let older = load("PROTONCORD_TEST_PREVIOUS");
        let old = apply(&older, &places, QUIETLY).unwrap();
        let first = version(&older.version).unwrap();
        drop(older);
        let plugin = places.home.join("plugins/protonncord.secure-messaging/plugin.json");
        let mut manifest = object(&fs::read(&plugin).unwrap(), "manifest").unwrap();
        manifest.insert("enabled".into(), true.into());
        fs::write(&plugin, serde_json::to_vec(&manifest).unwrap()).unwrap();
        let data = places.home.join("data");
        fs::create_dir_all(&data).unwrap();
        fs::write(data.join("user-data"), b"unchanged").unwrap();
        let newer = load("PROTONCORD_TEST_NEXT");
        assert!(version(&newer.version).unwrap() > first);
        let now = std::time::Instant::now();
        let new = apply(&newer, &places, QUIETLY).unwrap();
        eprintln!("upgrade {:?} for {} plugins", now.elapsed(), newer.folders("plugins").len());
        assert_ne!(old, new);
        assert_eq!(places.installed(), Some(new.clone()));
        assert_eq!(previous_runtime(&places), Some(old));
        assert_eq!(places.version(), Some(newer.version.clone()));
        assert_eq!(object(&fs::read(&plugin).unwrap(), "manifest").unwrap()["enabled"], true);
        assert_eq!(fs::read(data.join("user-data")).unwrap(), b"unchanged");
        let current_time = fs::metadata(places.current()).unwrap().modified().unwrap();
        let now = std::time::Instant::now();
        assert_eq!(apply(&newer, &places, QUIETLY).unwrap(), new);
        eprintln!("unchanged reinstall {:?}", now.elapsed());
        assert_eq!(fs::metadata(places.current()).unwrap().modified().unwrap(), current_time);
        clean(&places);
    }

    #[test]
    fn a_new_version_is_a_new_folder_and_the_users_own_choices_stay() {
        let places = places("versions");
        assert_eq!((places.installed(), places.version()), (None, None));
        let first = apply(&payload("1.0.0"), &places, QUIETLY).unwrap();
        assert_eq!(places.installed(), Some(first.clone()));
        assert_eq!(places.version().as_deref(), Some("1.0.0"));
        assert_eq!(fs::read(first.join("protoncord_phoenix_host.dll")).unwrap(), b"host 1.0.0");
        assert_eq!(fs::read(places.route()).unwrap(), b"launcher 1.0.0");
        let plugin = places.home.join("plugins").join("example.plugin");
        let manifest = || object(&fs::read(plugin.join("plugin.json")).unwrap(), "").unwrap();
        assert_eq!(manifest()["enabled"], false);
        // Nothing it asks for is approved by being installed.
        let data = places.home.join("data");
        let asked = protoncord_sandbox::grants::describe(
            &serde_json::from_value(manifest()["permissions"].clone()).unwrap(),
        );
        assert!(!protoncord_sandbox::grants::decided(&data, "example.plugin").reviewed(&asked));

        // The user turns the plugin on, changes the theme and adds their own.
        let mut on = manifest();
        on.insert("enabled".into(), true.into());
        fs::write(plugin.join("plugin.json"), serde_json::to_vec(&on).unwrap()).unwrap();
        let theme = places.home.join("themes").join("aurora").join("theme.json");
        fs::write(&theme, b"mine").unwrap();
        let own = places.home.join("plugins").join("their.own");
        fs::create_dir_all(&own).unwrap();
        fs::write(own.join("plugin.json"), b"{}").unwrap();

        let second = apply(&payload("1.1.0"), &places, QUIETLY).unwrap();
        assert_ne!(first, second);
        assert_eq!(places.installed(), Some(second.clone()));
        assert_eq!(places.version().as_deref(), Some("1.1.0"));
        assert_eq!(previous_runtime(&places), Some(first.clone()));
        assert_eq!(fs::read(places.route()).unwrap(), b"launcher 1.1.0");
        assert_eq!(manifest()["enabled"], true);
        assert_eq!(fs::read(plugin.join("example.dll")).unwrap(), b"plugin 1.1.0");
        assert_eq!(fs::read(&theme).unwrap(), b"mine");
        assert!(own.join("plugin.json").is_file());
        // The same version again changes nothing and is no error.
        assert_eq!(apply(&payload("1.1.0"), &places, QUIETLY), Ok(second));

        // Removed, what is the user's stays unless they said otherwise.
        remove(&places, Route::Leave, false, false).unwrap();
        assert!(places.installed().is_none() && !places.runtime().exists());
        assert!(plugin.join("plugin.json").is_file() && theme.is_file());
        fs::write(places.home.join("vault.bin"), b"another client's").unwrap();
        remove(&places, Route::Leave, true, false).unwrap();
        assert!(!places.home.join("plugins").exists() && !places.home.join("themes").exists());
        assert!(places.home.join("vault.bin").is_file());
        clean(&places);
    }

    #[test]
    fn an_interrupted_batch_preserves_the_previous_files_on_a_late_file_error() {
        let places = places("late-rename");
        let first = apply(&payload("1.0.0"), &places, QUIETLY).unwrap();
        let mut batch = Batch::default();
        let original = places.home.join("plugins/example.plugin/example.dll");
        batch.add(&original, b"new library".as_slice(), false);
        let later = places.home.join("plugins/example.plugin/new.dll");
        batch.add(&later, b"second library".as_slice(), false);
        batch.stage().unwrap();
        // Something else takes the second one's place meanwhile.
        fs::create_dir(&later).unwrap();
        assert!(batch.commit(|| Ok(())).is_err());
        assert_eq!(fs::read(&original).unwrap(), b"plugin 1.0.0");
        assert_eq!(places.installed(), Some(first));
        assert!(later.is_dir());
        clean(&places);
    }

    #[test]
    fn a_damaged_manifest_is_mended_and_one_that_cannot_be_read_is_kept() {
        use std::os::windows::fs::OpenOptionsExt;
        let places = places("damaged-manifest");
        let first = apply(&payload("1.0.0"), &places, QUIETLY).unwrap();
        let manifest = places.home.join("plugins/example.plugin/plugin.json");
        let on = br#"{"id":"example.plugin","library":"example.dll","enabled":true}"#;
        fs::write(&manifest, on).unwrap();
        // Open for no one else, it might say anything: nothing is installed.
        let held = fs::File::options().read(true).share_mode(0).open(&manifest).unwrap();
        assert!(apply(&payload("2.0.0"), &places, QUIETLY).unwrap_err().contains("plugin.json"));
        assert_eq!(places.installed(), Some(first));
        drop(held);
        assert_eq!(fs::read(&manifest).unwrap(), on);
        fs::write(&manifest, b"{").unwrap();
        apply(&payload("2.0.0"), &places, QUIETLY).unwrap();
        assert_eq!(object(&fs::read(&manifest).unwrap(), "").unwrap()["enabled"], false, "as it comes");
        clean(&places);
    }

    #[test]
    fn an_install_in_progress_cannot_be_overwritten() {
        let places = places("busy");
        apply(&payload("1.0.0"), &places, QUIETLY).unwrap();
        let lock = fs::File::open(places.local.join("install.lock")).unwrap();
        lock.lock().unwrap();
        let result = apply(&payload("2.0.0"), &places, QUIETLY);
        assert!(result.unwrap_err().contains("already being installed"));
        assert!(remove(&places, Route::Leave, false, false).unwrap_err().contains("already being installed"));
        assert_eq!(places.version().as_deref(), Some("1.0.0"));
        drop(lock);
        clean(&places);
    }

    #[test]
    fn late_failure_restores_the_route_plugin_and_active_pointer() {
        let places = places("late-failure");
        let first = apply(&payload("1.0.0"), &places, QUIETLY).unwrap();
        let dir = places.home.join("plugins/example.plugin");
        let before = fs::read(dir.join("plugin.json")).unwrap();
        let mut changed = payload("1.1.0");
        changed.files.iter_mut().find(|(name, _)| name.ends_with("plugin.json")).unwrap().1 =
            br#"{"id":"example.plugin","version":"2","library":"example.dll"}"#.to_vec();
        let result = apply(&changed, &places, Options { route: Route::Quiet, approve: false });
        assert!(result.unwrap_err().contains("Discord Phoenix is not installed"));
        assert_eq!(places.installed(), Some(first));
        assert_eq!(fs::read(places.route()).unwrap(), b"launcher 1.0.0");
        assert_eq!(fs::read(dir.join("example.dll")).unwrap(), b"plugin 1.0.0");
        assert_eq!(fs::read(dir.join("plugin.json")).unwrap(), before);
        assert_eq!(fs::read_dir(dir).unwrap().count(), 2);
        clean(&places);
    }

    #[test]
    fn a_bad_plugin_or_downgrade_never_activates_a_new_runtime() {
        let places = places("preflight");
        let first = apply(&payload("1.0.0"), &places, QUIETLY).unwrap();
        let mut broken = payload("2.0.0");
        broken.files.push(("plugins/z/plugin.json".into(), br#"{"id":"bad","library":"absent.dll"}"#.to_vec()));
        assert!(apply(&broken, &places, QUIETLY).unwrap_err().contains("absent.dll"));
        assert_eq!(places.installed(), Some(first));
        assert_eq!(fs::read(places.home.join("plugins/example.plugin/example.dll")).unwrap(), b"plugin 1.0.0");
        assert!(apply(&payload("0.8.0"), &places, Options {route: Route::Quiet, approve: false}).unwrap_err().contains("newer"));
        assert!(unattended(&payload("0.8.0"), &places, Route::Ask).unwrap_err().contains("newer"));
        let custom = places.runtime().join("user-files");
        fs::create_dir(&custom).unwrap();
        apply(&payload("3.0.0"), &places, QUIETLY).unwrap();
        assert!(custom.is_dir());
        clean(&places);
    }

    #[test]
    fn a_theme_the_user_removed_is_not_brought_back() {
        let places = places("removed-theme");
        apply(&payload("1.0.0"), &places, QUIETLY).unwrap();
        let themes = places.home.join("themes");
        assert!(themes.join("aurora").join("theme.json").is_file());
        // Removed on the Themes page, which notes it.
        fs::remove_dir_all(themes.join("aurora")).unwrap();
        fs::write(themes.join(REMOVED_THEMES), "midnight-orchid\n aurora \n").unwrap();
        apply(&payload("1.1.0"), &places, QUIETLY).unwrap();
        assert!(!themes.join("aurora").exists());
        // A name that is only part of a removed one's is not removed.
        assert!(was_removed("aurora\n", "aurora") && !was_removed("aurora-2\n", "aurora") && !was_removed("", "aurora"));
        // Made again, or the note gone, it is added as before.
        fs::remove_file(themes.join(REMOVED_THEMES)).unwrap();
        apply(&payload("1.2.0"), &places, QUIETLY).unwrap();
        assert!(themes.join("aurora").join("theme.json").is_file());
        clean(&places);
    }

    #[test]
    fn a_developers_install_approves_what_the_plugins_ask_for() {
        let places = places("approve");
        apply(&payload("1.0.0"), &places, Options { route: Route::Leave, approve: true }).unwrap();
        let asked = protoncord_sandbox::grants::describe(
            &serde_json::from_str(r#"{"messages":["read"],"net":["example.com"]}"#).unwrap(),
        );
        let decided = protoncord_sandbox::grants::decided(&places.home.join("data"), "example.plugin");
        assert!(decided.reviewed(&asked) && asked.iter().all(|permission| decided.allows(permission)));
        clean(&places);
    }

    #[test]
    fn a_payload_that_is_not_whole_installs_nothing() {
        let places = places("partial");
        let mut partial = payload("1.0.0");
        partial.files.retain(|(name, _)| name != "runtime/protoncord_phoenix_host.dll");
        assert!(apply(&partial, &places, QUIETLY).unwrap_err().contains("protoncord_phoenix_host.dll"));
        assert!(places.installed().is_none() && !places.home.exists());
        // Without Discord there is no route to set, and what was in use
        // before stays in use.
        let first = apply(&payload("1.0.0"), &places, QUIETLY).unwrap();
        let error = apply(&payload("2.0.0"), &places, Options { route: Route::Quiet, approve: false }).unwrap_err();
        assert!(error.contains("Discord Phoenix is not installed"), "{error}");
        assert_eq!(places.installed(), Some(first));
        assert_eq!(places.version().as_deref(), Some("1.0.0"));
        // A plugin cannot name its way out of the plugins folder.
        let plugins = places.home.join("plugins");
        for id in ["..", "a/b", "a\\b", ""] {
            let manifest = format!(r#"{{"id":{},"library":"x.dll"}}"#, serde_json::to_string(id).unwrap());
            assert!(plugin(&[("plugin.json", manifest.as_bytes()), ("x.dll", b"x")], &plugins, false).is_err(), "{id}");
        }
        assert!(plugin(&[("plugin.json", br#"{"id":"a.b","library":"..\\x.dll"}"#)], &plugins, false).is_err());
        clean(&places);
    }

    #[test]
    fn a_renamed_plugin_is_installed_as_the_one_it_was() {
        let places = places("renamed");
        let plugins = places.home.join("plugins");
        let data = places.home.join("data");
        let (old, now) = protoncord_sandbox::grants::RENAMED[0];
        let asked = r#""permissions":{"messages":["read"]}"#;
        let before = format!(r#"{{"id":"{old}","library":"old.dll","enabled":false,{asked}}}"#);
        plugin(&[("plugin.json", before.as_bytes()), ("old.dll", b"x")], &plugins, true).unwrap();
        let after = format!(r#"{{"id":"{now}","library":"new.dll",{asked}}}"#);
        let folder = plugin(&[("plugin.json", after.as_bytes()), ("new.dll", b"x")], &plugins, false).unwrap();
        assert!(!plugins.join(old).exists());
        let installed: Value = serde_json::from_slice(&fs::read(folder.join("plugin.json")).unwrap()).unwrap();
        assert_eq!(installed["enabled"], false, "off, as the old one was");
        let asked = protoncord_sandbox::grants::describe(&serde_json::from_str(r#"{"messages":["read"]}"#).unwrap());
        assert!(protoncord_sandbox::grants::decided(&data, now).reviewed(&asked));
        clean(&places);
    }

    #[test]
    fn the_programs_a_plugin_names_are_installed_beside_it() {
        let places = places("programs");
        let plugins = places.home.join("plugins");
        let manifest = br#"{"id":"with.tool","library":"x.dll","programs":["tool.exe"]}"#;
        let folder = plugin(&[("plugin.json", manifest), ("x.dll", b"x"), ("tool.exe", b"one")], &plugins, false).unwrap();
        assert_eq!(fs::read(folder.join("tool.exe")).unwrap(), b"one");
        // A newer one takes its place, and the same one again is left as it is.
        plugin(&[("plugin.json", manifest), ("x.dll", b"x"), ("tool.exe", b"two")], &plugins, false).unwrap();
        plugin(&[("plugin.json", manifest), ("x.dll", b"x"), ("tool.exe", b"two")], &plugins, false).unwrap();
        assert_eq!(fs::read(folder.join("tool.exe")).unwrap(), b"two");
        let left: Vec<String> = fs::read_dir(&folder).unwrap().map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned()).collect();
        assert_eq!(left.len(), 3, "{left:?}");
        // It comes whole or not at all, and names only files of its own folder.
        let error = plugin(&[("plugin.json", manifest), ("x.dll", b"x")], &plugins, false).unwrap_err();
        assert!(error.contains("came without tool.exe"), "{error}");
        for name in ["..\\\\tool.exe", "a/tool.exe", "", "x.dll", "plugin.json"] {
            let manifest = format!(r#"{{"id":"with.tool","library":"x.dll","programs":["{name}"]}}"#);
            let files: [(&str, &[u8]); 3] = [("plugin.json", manifest.as_bytes()), ("x.dll", b"x"), ("tool.exe", b"three")];
            assert!(plugin(&files, &plugins, false).unwrap_err().contains("not named as one is"), "{name}");
        }
        assert_eq!(fs::read(folder.join("tool.exe")).unwrap(), b"two");
        clean(&places);
    }

    #[test]
    fn a_program_in_use_is_moved_aside_for_the_new_one() {
        let replace_program = |path: &Path, bytes: &[u8]| {
            let mut batch = Batch::default();
            batch.add(path, bytes, true);
            batch.commit(|| Ok(()))
        };
        let places = places("in-use");
        let route = places.route();
        fs::create_dir_all(route.parent().unwrap()).unwrap();
        // The command prompt, waiting for a key that never comes, stands in
        // for a launcher that is running.
        fs::copy(std::env::var_os("ComSpec").expect("ComSpec is set"), &route).unwrap();
        let mut held = Command::new(&route)
            .args(["/c", "pause"])
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::null())
            .creation_flags(CREATE_NO_WINDOW)
            .spawn()
            .unwrap();
        assert!(fs::write(&route, b"over it").is_err(), "Windows let a running program be written over");
        replace_program(&route, b"new launcher").unwrap();
        assert_eq!(fs::read(&route).unwrap(), b"new launcher");
        let names = || {
            let mut names: Vec<String> = fs::read_dir(route.parent().unwrap())
                .unwrap()
                .flatten()
                .map(|entry| entry.file_name().to_string_lossy().into_owned())
                .collect();
            names.sort();
            names
        };
        assert_eq!(names().len(), 2, "{:?}", names());
        held.kill().unwrap();
        held.wait().unwrap();
        // The next install clears away the one that was in use.
        replace_program(&route, b"newer launcher").unwrap();
        assert_eq!(names(), [LAUNCHER]);
        clean(&places);
    }
}
