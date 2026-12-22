//! Puts a payload where ProtonnCord runs from, and takes it away again.
//!
//! The runtime goes into a folder named by a digest of its files, under
//! `%LOCALAPPDATA%\ProtonnCord\runtime`, so a new version never replaces a
//! file a running Discord has loaded. `runtime\current` names the folder in
//! use and `runtime\route` holds the launcher Windows starts Discord
//! through: the one thing that needs an administrator, once, since neither
//! moves when the runtime does. Plugins and themes go to
//! `%APPDATA%\ProtonnCord`, where the user's own are.

use crate::payload::{Payload, digest, digest_more};
use serde_json::{Map, Value};
use std::{
    fs, io,
    os::windows::process::CommandExt,
    path::{Path, PathBuf},
    process::Command,
};

const CREATE_NO_WINDOW: u32 = 0x0800_0000;
/// The launcher Windows starts Discord through, in `runtime\route`.
const LAUNCHER: &str = "protoncordw.exe";
/// The console tool of a runtime, which sets the route up.
const TOOL: &str = "protoncord.exe";
/// The library a runtime is: what the launcher loads into Discord.
const HOST: &str = "protoncord_phoenix_host.dll";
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

    fn route(&self) -> PathBuf {
        self.runtime().join("route").join(LAUNCHER)
    }

    /// The folder of the runtime in use, if one is installed this way.
    pub fn installed(&self) -> Option<PathBuf> {
        let name = fs::read_to_string(self.current()).ok()?;
        let name = name.trim();
        let named = name.len() == 16 && name.bytes().all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte));
        named.then(|| self.runtime().join(name)).filter(|folder| folder.join(TOOL).is_file())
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

/// Writes beside `destination` and renames, so nothing ever reads half a
/// file.
fn replace(destination: &Path, bytes: &[u8]) -> io::Result<()> {
    let partial = destination.with_extension(format!("{}.partial", std::process::id()));
    fs::write(&partial, bytes)?;
    fs::rename(&partial, destination).inspect_err(|_| {
        let _ = fs::remove_file(&partial);
    })
}

/// [`replace`] for a program that may be running, which Windows lets be
/// renamed but not written over: the one in use is moved aside and removed
/// by a later install.
fn replace_program(destination: &Path, bytes: &[u8]) -> io::Result<()> {
    if fs::read(destination).ok().as_deref() == Some(bytes) {
        return Ok(());
    }
    let folder = destination.parent().expect("a program in a folder");
    fs::create_dir_all(folder)?;
    for old in fs::read_dir(folder)?.flatten().map(|entry| entry.path()) {
        if old.extension().is_some_and(|extension| extension == "old") {
            let _ = fs::remove_file(old);
        }
    }
    if replace(destination, bytes).is_ok() {
        return Ok(());
    }
    let aside = destination.with_extension(format!("{}.old", std::process::id()));
    fs::rename(destination, aside)?;
    replace(destination, bytes)
}

/// Puts the files of `payload`'s runtime in their folder and returns it.
/// Nothing uses them until `current` names it.
fn runtime_files(payload: &Payload, places: &Places) -> Result<PathBuf, String> {
    let files = payload.runtime();
    for needed in [TOOL, LAUNCHER, HOST, "protoncord-plugin.exe"] {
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
    fs::create_dir_all(&folder).map_err(|error| told("create", &folder, error))?;
    for (file, bytes) in files {
        let destination = folder.join(file);
        // Installed before, its files may be in use and are what they
        // should be already.
        if fs::read(&destination).ok().as_deref() != Some(bytes) {
            replace(&destination, bytes).map_err(|error| told("write", &destination, error))?;
        }
    }
    let version = folder.join("version");
    replace(&version, payload.version.as_bytes()).map_err(|error| told("write", &version, error))?;
    Ok(folder)
}

/// Installs the runtime of `payload` and makes it the one in use.
fn runtime(payload: &Payload, places: &Places) -> Result<PathBuf, String> {
    let folder = runtime_files(payload, places)?;
    let launcher = payload.runtime().into_iter().find(|(file, _)| *file == LAUNCHER).expect("checked above").1;
    replace_program(&places.route(), launcher).map_err(|error| told("write", &places.route(), error))?;
    // Last, once everything it names is there.
    let name = folder.file_name().expect("a runtime's folder is named").as_encoded_bytes();
    replace(&places.current(), name).map_err(|error| told("write", &places.current(), error))?;
    Ok(folder)
}

/// Does ahead what an update can have done while Discord still runs: puts
/// the runtime's files where they go, without using them yet, and has it
/// look at the Discord installed, so that the first start with this version
/// need not. Installing it later finds both done.
pub fn prepare(payload: &Payload, places: &Places) -> Result<(), String> {
    let folder = runtime_files(payload, places)?;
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
            && name.bytes().all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'-' | b'_'))
    };
    if !plain(&id) || !plain(&library) {
        return Err(format!("the plugin {id:?} is not named as a plugin is"));
    }
    let bytes = file(&library).ok_or_else(|| format!("the plugin {id} came without {library}"))?;
    let destination = plugins.join(&id);
    let data = plugins.parent().ok_or("the plugins folder has no parent")?.join("data");
    let read = |folder: &Path| fs::read(folder.join("plugin.json")).ok().and_then(|text| object(&text, "").ok());
    // A plugin renamed since it was installed is the same plugin: it is on
    // if it was, with what the user allowed it, and the old folder goes.
    // Its data is moved by the host, once nothing has it open.
    let mut installed = read(&destination);
    for old in protoncord_sandbox::grants::former_ids(&id) {
        let folder = plugins.join(old);
        if installed.is_none() {
            installed = read(&folder);
        }
        protoncord_sandbox::grants::adopt(&data, old, &id).map_err(|error| format!("cannot give {id} what {old} was allowed: {error}"))?;
        let _ = fs::remove_dir_all(&folder);
    }
    fs::create_dir_all(&destination).map_err(|error| told("create", &destination, error))?;
    if let Some(installed) = installed {
        // A manifest without the switch is one that is on.
        manifest.insert("enabled".into(), installed.get("enabled").cloned().unwrap_or(Value::Bool(true)));
    }
    // Earlier versions installed libraries under names with a digest.
    let stem = library.trim_end_matches(".dll");
    for entry in fs::read_dir(&destination).into_iter().flatten().flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        if name.starts_with(&format!("{stem}-")) && name.ends_with(".dll") {
            let _ = fs::remove_file(entry.path());
        }
    }
    let target = destination.join(&library);
    if fs::read(&target).ok().as_deref() != Some(bytes) {
        replace(&target, bytes).map_err(|error| told("write", &target, error))?;
    }
    // What comes with it for something else to run, which may be running.
    let programs: Vec<String> =
        manifest.get("programs").and_then(Value::as_array).into_iter().flatten().filter_map(|name| name.as_str().map(str::to_owned)).collect();
    for program in &programs {
        if !plain(program) || *program == library || program == "plugin.json" {
            return Err(format!("the plugin {id} names a program {program:?} that is not named as one is"));
        }
        let bytes = file(program).ok_or_else(|| format!("the plugin {id} came without {program}"))?;
        let target = destination.join(program);
        replace_program(&target, bytes).map_err(|error| told("write", &target, error))?;
    }
    if approve {
        let text = String::from_utf8_lossy(manifest_bytes);
        protoncord_sandbox::grants::approve_manifest_text(&data, &text)
            .map_err(|error| format!("cannot approve {id}: {error}"))?;
    }
    let mut text = serde_json::to_string_pretty(&Value::Object(manifest)).map_err(|error| error.to_string())?;
    text.push('\n');
    let target = destination.join("plugin.json");
    if fs::read(&target).ok().as_deref() != Some(text.as_bytes()) {
        replace(&target, text.as_bytes()).map_err(|error| told("write", &target, error))?;
    }
    Ok(destination)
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
fn themes(payload: &Payload, places: &Places) -> Result<(), String> {
    let removed = fs::read_to_string(places.home.join("themes").join(REMOVED_THEMES)).unwrap_or_default();
    for (name, files) in payload.folders("themes") {
        let folder = places.home.join("themes").join(name);
        if folder.exists() || was_removed(&removed, name) {
            continue;
        }
        fs::create_dir_all(&folder).map_err(|error| told("create", &folder, error))?;
        for (file, bytes) in files {
            fs::write(folder.join(file), bytes).map_err(|error| told("write", &folder.join(file), error))?;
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

/// Removes the runtimes that are not `current`. One a running Discord has
/// loaded cannot be removed and is left for the next install.
fn remove_old_runtimes(places: &Places, current: &Path) {
    for entry in fs::read_dir(places.runtime()).into_iter().flatten().flatten() {
        let path = entry.path();
        if path.is_dir() && path != current && entry.file_name() != "route" {
            let _ = fs::remove_dir_all(path);
        }
    }
}

/// Installs `payload`: the runtime, then the route to it, then the plugins
/// and themes. Returns the runtime's folder. A Discord that is running
/// keeps the runtime it has until it is started again.
pub fn apply(payload: &Payload, places: &Places, options: Options) -> Result<PathBuf, String> {
    let previous = places.installed();
    let folder = runtime(payload, places)?;
    if let Err(error) = set_route(&folder, places, options.route) {
        // Without the route nothing would start what was just installed:
        // what was in use stays in use.
        if let Some(previous) = previous.as_ref().and_then(|previous| previous.file_name()) {
            let _ = replace(&places.current(), previous.to_string_lossy().as_bytes());
        } else {
            let _ = fs::remove_file(places.current());
        }
        return Err(error);
    }
    let plugins = places.home.join("plugins");
    for (_, files) in payload.folders("plugins") {
        let files: Vec<(&str, &[u8])> = files.into_iter().collect();
        plugin(&files, &plugins, options.approve)?;
    }
    themes(payload, places)?;
    remove_old_runtimes(places, &folder);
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
        assert!(!first.exists(), "the runtime no longer in use was left");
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
