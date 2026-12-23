//! `install`, `uninstall`, `plugin` and `package`.
//!
//! What is installed, and how, is `protoncord-installer`'s: the same code
//! puts a developer's build in place here and a user's download in place
//! from `ProtonnCord-Setup.exe`, which `package` makes.

use crate::files::{self, Result};
use protoncord_installer::{
    install::{self as installer, Options, Places, Route},
    payload::Payload,
};
use std::{
    fs,
    path::{Path, PathBuf},
    process::Command,
};

const RUNTIME: [&str; 4] = [
    "protoncord.exe",
    "protoncordw.exe",
    "protoncord_phoenix_host.dll",
    // The program each plugin runs in, sandboxed.
    "protoncord-plugin.exe",
];
/// A plugin earlier builds installed for developers. The Developer page in
/// settings does what it did; `install` takes it away.
const RETIRED: &str = "protoncord.diagnostics";

pub fn install() -> Result {
    files::build()?;
    let places = Places::standard()?;
    migrate(&places.home)?;
    // Building it here and installing it is the developer's say-so for
    // what the bundled plugins ask for.
    let runtime = installer::apply(&payload()?, &places, Options { route: Route::Ask, approve: true })?;
    retire(&places.home.join("plugins"));
    if let Ok(legacy) = files::legacy() {
        let _ = fs::remove_dir_all(legacy.join("runtime"));
    }
    println!("Installed the runtime in {}", runtime.display());
    println!("Plugins and themes: {}", places.home.display());
    println!("Start Discord Phoenix normally; ProtonnCord loads with it.");
    Ok(())
}

/// Makes `target\dist\ProtonnCord-Setup.exe`: the setup program with the
/// runtime, the plugins and the example themes of this build after it.
pub fn package() -> Result<PathBuf> {
    files::build()?;
    let payload = payload()?;
    let mut setup = fs::read(files::release().join("protonncord-setup.exe"))
        .map_err(|error| format!("cannot read the setup program: {error}"))?;
    needs_only_windows("protonncord-setup.exe", &setup)?;
    for (name, bytes) in &payload.files {
        needs_only_windows(name, bytes)?;
    }
    setup.extend(payload.pack()?);
    // What a user downloads must come back out as what went in.
    if !payload.matches_image(&setup)? {
        return Err("the packaged setup program does not hold what was put in it".into());
    }
    let dist = files::root().join("target").join("dist");
    fs::create_dir_all(&dist).map_err(|error| error.to_string())?;
    let destination = dist.join(installer::SETUP);
    files::replace(&destination, &setup).map_err(|error| error.to_string())?;
    println!(
        "{} ({:.1} MB): ProtonnCord {} with {} plugins",
        destination.display(),
        setup.len() as f64 / 1_048_576.0,
        payload.version,
        payload.folders("plugins").len()
    );
    Ok(destination)
}

/// Refuses a program that needs the Visual C++ redistributable, which is not
/// part of Windows: where it is missing nothing would start, the setup
/// program included. The runtime is linked in (`.cargo/config.toml`), which
/// a build with its own `RUSTFLAGS` would undo.
fn needs_only_windows(name: &str, bytes: &[u8]) -> Result {
    let holds = |library: &str| {
        let library = library.as_bytes();
        bytes.windows(library.len()).any(|part| part.eq_ignore_ascii_case(library))
    };
    match ["vcruntime140", "msvcp140"].into_iter().find(|library| holds(library)) {
        Some(library) => Err(format!("{name} needs {library}.dll, which Windows does not have")),
        None => Ok(()),
    }
}

/// The version of this build.
pub fn version() -> &'static str {
    env!("CARGO_PKG_VERSION")
}

/// Removes the plugin folders that hold [`RETIRED`], as installed by an
/// earlier build. What it stored in `data` stays.
fn retire(plugins: &Path) {
    for folder in folders(plugins, "plugin.json") {
        if is_retired(&folder) && fs::remove_dir_all(&folder).is_ok() {
            println!("Removed {}: the Developer page in settings replaces it", folder.display());
        }
    }
}

/// Whether the plugin in `folder` is [`RETIRED`].
fn is_retired(folder: &Path) -> bool {
    fs::read_to_string(folder.join("plugin.json"))
        .ok()
        .and_then(|text| serde_json::from_str::<serde_json::Value>(text.strip_prefix('\u{feff}').unwrap_or(&text)).ok())
        .is_some_and(|manifest| manifest.get("id").and_then(serde_json::Value::as_str) == Some(RETIRED))
}

/// What this build installs: the runtime, the bundled plugins and the
/// example themes.
fn payload() -> Result<Payload> {
    let read = |path: PathBuf| fs::read(&path).map_err(|error| format!("cannot read {}: {error}", path.display()));
    let mut payload = Payload { version: version().to_owned(), files: Vec::new() };
    for name in RUNTIME {
        payload.files.push((format!("runtime/{name}"), read(files::release().join(name))?));
    }
    for plugin in folders(&files::root().join("native").join("plugins"), "plugin.json") {
        let folder = plugin.file_name().expect("a folder").to_string_lossy().into_owned();
        for (name, bytes) in built_plugin(&plugin)? {
            payload.files.push((format!("plugins/{folder}/{name}"), bytes));
        }
    }
    for theme in folders(&files::root().join("themes"), "theme.json") {
        let folder = theme.file_name().expect("a folder").to_string_lossy().into_owned();
        // All of a theme's folder: its image is beside its `theme.json`.
        for file in theme_files(&theme)? {
            let name = file.file_name().expect("a file").to_string_lossy().into_owned();
            payload.files.push((format!("themes/{folder}/{name}"), read(file)?));
        }
    }
    Ok(payload)
}

/// The files of the theme in `folder`, in order. A theme is one folder of
/// files; anything else in it is not part of it.
pub fn theme_files(folder: &Path) -> Result<Vec<PathBuf>> {
    let mut files: Vec<PathBuf> = fs::read_dir(folder)
        .map_err(|error| format!("cannot read {}: {error}", folder.display()))?
        .filter_map(std::result::Result::ok)
        .map(|entry| entry.path())
        .filter(|path| path.is_file())
        .collect();
    files.sort();
    Ok(files)
}

/// The folders in `root` that hold a file named `marker`, in order.
fn folders(root: &Path, marker: &str) -> Vec<PathBuf> {
    let mut folders: Vec<PathBuf> = fs::read_dir(root)
        .into_iter()
        .flatten()
        .filter_map(std::result::Result::ok)
        .map(|entry| entry.path())
        .filter(|path| path.join(marker).is_file())
        .collect();
    folders.sort();
    folders
}

/// The files of the plugin in `source` by name: its manifest, and as
/// built its library and the programs its manifest says come with it.
fn built_plugin(source: &Path) -> Result<Vec<(String, Vec<u8>)>> {
    let path = source.join("plugin.json");
    let manifest = fs::read(&path).map_err(|error| format!("cannot read {}: {error}", path.display()))?;
    let text = String::from_utf8_lossy(&manifest);
    let named = serde_json::from_str::<serde_json::Value>(text.strip_prefix('\u{feff}').unwrap_or(&text))
        .map_err(|error| format!("{} is not a manifest: {error}", path.display()))?;
    let library = named.get("library").and_then(|library| library.as_str()).ok_or_else(|| format!("{} has no library", path.display()))?;
    let programs = named.get("programs").and_then(|programs| programs.as_array()).into_iter().flatten().filter_map(|name| name.as_str());
    let mut files = Vec::new();
    for name in std::iter::once(library).chain(programs) {
        let built = files::release().join(name);
        files.push((name.to_owned(), fs::read(&built).map_err(|error| format!("cannot read {}: {error}", built.display()))?));
    }
    files.insert(0, ("plugin.json".to_owned(), manifest));
    Ok(files)
}

/// Builds `native/plugins/<name>` into the plugins folder. A running
/// ProtonnCord reloads it.
pub fn plugin(name: &str) -> Result {
    let source = files::root().join("native").join("plugins").join(name);
    if !source.join("plugin.json").is_file() {
        return Err(format!("{} has no plugin.json", source.display()));
    }
    // The plugin, and the programs that come with it if it has any; with
    // `PROTONCORD_PREBUILT`, as built elsewhere into `target\release`.
    let prebuilt = std::env::var_os("PROTONCORD_PREBUILT").is_some();
    for manifest in [source.join("Cargo.toml"), source.join("server").join("Cargo.toml")] {
        if manifest.is_file() && !prebuilt {
            files::cargo(&["build", "--release", "--manifest-path", &manifest.to_string_lossy()])?;
        }
    }
    let installed = install_plugin(&source, &files::home()?.join("plugins"))?;
    println!("Installed {}", installed.display());
    Ok(())
}

/// Moves plugins, themes and plugin data from where earlier versions kept
/// them. Existing files are left alone, so this is safe to repeat.
fn migrate(home: &Path) -> Result {
    let legacy = files::legacy()?;
    let moved = |source: &Path, destination: &Path| {
        files::copy_tree(source, destination).map_err(|error| format!("cannot move {}: {error}", source.display()))
    };
    // A plugin at a time: the retired one is not brought along, or a
    // running Discord would start it only for `retire` to take it away.
    for plugin in folders(&legacy.join("plugins"), "plugin.json") {
        if !is_retired(&plugin) {
            moved(&plugin, &home.join("plugins").join(plugin.file_name().expect("a folder")))?;
        }
    }
    for folder in ["themes", "data"] {
        let source = legacy.join(folder);
        if source.is_dir() {
            moved(&source, &home.join(folder))?;
        }
    }
    Ok(())
}

/// Copies a built plugin into `plugins\<id>`, keeping whether the user had
/// it enabled.
///
/// Installing a plugin this way is the user's say-so for what it asks for:
/// it is approved here, as switching it on in settings would, so it runs
/// without being asked about again.
pub fn install_plugin(source: &Path, plugins: &Path) -> Result<PathBuf> {
    let files = built_plugin(source)?;
    let files: Vec<(&str, &[u8])> = files.iter().map(|(name, bytes)| (name.as_str(), bytes.as_slice())).collect();
    installer::plugin(&files, plugins, true)
}

/// A runtime's console tool from before the runtime in use was named in a
/// file, to remove the route such an install set.
fn earlier_tool(local: &Path) -> Option<PathBuf> {
    fs::read_dir(local.join("runtime"))
        .ok()?
        .filter_map(std::result::Result::ok)
        .map(|entry| entry.path().join("protoncord.exe"))
        .filter(|path| path.is_file())
        .max_by_key(|path| fs::metadata(path).and_then(|m| m.modified()).ok())
}

/// Removes the route and the runtime. Plugins, themes and their data stay.
pub fn uninstall() -> Result {
    let places = Places::standard()?;
    if places.installed().is_none()
        && let Some(tool) = earlier_tool(&places.local)
    {
        let status = Command::new(tool)
            .arg("uninstall-route")
            .arg("--phoenix")
            .arg(&places.phoenix)
            .status()
            .map_err(|e| format!("cannot remove route: {e}"))?;
        if !status.success() {
            return Err("route removal was not completed".into());
        }
    }
    installer::remove(&places, Route::Ask, false, false)?;
    println!("Plugins, themes and data were kept in {}", places.home.display());
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Every plugin's manifest names the ID, name and version its library
    /// was compiled with: a host refuses a plugin whose two disagree, so a
    /// version raised in one alone installs a plugin that never starts.
    #[test]
    fn every_manifest_matches_its_compiled_descriptor() {
        let plugins = files::root().join("native").join("plugins");
        let (mut checked, mut wrong) = (0, Vec::new());
        for folder in folders(&plugins, "plugin.json") {
            let source = fs::read_to_string(folder.join("src").join("lib.rs")).unwrap_or_default();
            let Some(start) = source.find("export_plugin! {") else { continue };
            let block = &source[start..start + source[start..].find('}').expect("the macro's end")];
            let field = |name: &str| {
                let at = block.find(&format!("{name}: \"")).map(|at| at + name.len() + 3)?;
                Some(block[at..at + block[at..].find('"')?].to_owned())
            };
            let text = fs::read_to_string(folder.join("plugin.json")).expect("a readable manifest");
            let manifest: serde_json::Value =
                serde_json::from_str(text.strip_prefix('\u{feff}').unwrap_or(&text)).expect("a JSON manifest");
            checked += 1;
            for key in ["id", "name", "version"] {
                let compiled = field(key);
                if compiled.as_deref() != manifest[key].as_str() {
                    wrong.push(format!("{}: {key} {:?} in plugin.json, {compiled:?} compiled", folder.display(), manifest[key]));
                }
            }
        }
        assert!(checked > 10, "only {checked} plugins found");
        assert!(wrong.is_empty(), "{wrong:#?}");
    }

    /// An option the user writes or sets by hand is a field on the plugin's
    /// page, and its manifest declares it as one: no plugin keeps the Change button that opened a
    /// window for it, or asks to show windows it never shows.
    #[test]
    fn every_text_option_is_a_field_on_the_page() {
        let plugins = files::root().join("native").join("plugins");
        let (mut checked, mut wrong) = (0, Vec::new());
        for folder in folders(&plugins, "plugin.json") {
            let source = fs::read_to_string(folder.join("src").join("lib.rs")).unwrap_or_default();
            let written = ["text", "field", "number", "slider", "colour", "font", "people", "list", "table"];
            if !written.iter().any(|kind| source.contains(&format!("Opt::{kind}("))) {
                continue;
            }
            checked += 1;
            let text = fs::read_to_string(folder.join("plugin.json")).expect("a readable manifest");
            let manifest: serde_json::Value =
                serde_json::from_str(text.strip_prefix('\u{feff}').unwrap_or(&text)).expect("a JSON manifest");
            let items = manifest["settings"]["items"].as_array().cloned().unwrap_or_default();
            let changes = items.iter().any(|item| item["id"].as_str().is_some_and(|id| id.ends_with(".change")));
            // One that shows only after another choice is not on the page
            // at first, which is the one the manifest declares.
            let fields = source.contains("Opt::only(") || items.iter().any(|item| item["kind"] == "input");
            let dialogs = manifest["permissions"]["desktop"].as_array().is_some_and(|all| all.iter().any(|one| one == "dialogs"));
            let shows = [".ask(", ".show("].iter().any(|call| source.contains(call));
            if changes || !fields || (dialogs && !shows) {
                wrong.push(folder.file_name().unwrap_or_default().to_string_lossy().into_owned());
            }
        }
        assert!(checked > 40, "only {checked} plugins with text options found in {}", plugins.display());
        assert!(wrong.is_empty(), "text options that are not fields, or windows asked for and never shown, in: {wrong:?}");
    }
}
