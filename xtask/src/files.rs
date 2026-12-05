//! Paths and file helpers shared by the commands.

use std::{
    env, fs, io,
    path::{Path, PathBuf},
    process::Command,
};

pub type Result<T = ()> = std::result::Result<T, String>;

/// The repository root: the one xtask runs from, `<root>\target\release`,
/// or else the one it was built in. An xtask built on another machine and
/// copied into `target\release` then works on this checkout.
pub fn root() -> PathBuf {
    let running = env::current_exe().ok().and_then(|exe| Some(exe.parent()?.parent()?.parent()?.to_owned()));
    running.filter(|root| root.join("xtask").join("Cargo.toml").is_file()).unwrap_or_else(|| {
        Path::new(env!("CARGO_MANIFEST_DIR"))
            .parent()
            .expect("xtask lives in the repository")
            .to_owned()
    })
}

pub fn release() -> PathBuf {
    root().join("target").join("release")
}

fn known(variable: &str) -> Result<PathBuf> {
    env::var_os(variable)
        .map(PathBuf::from)
        .ok_or_else(|| format!("{variable} is not set"))
}

/// `%APPDATA%\ProtonnCord`: plugins, themes, plugin data and logs.
pub fn home() -> Result<PathBuf> {
    Ok(known("APPDATA")?.join("ProtonnCord"))
}

/// Where earlier versions kept everything.
pub fn legacy() -> Result<PathBuf> {
    Ok(known("LOCALAPPDATA")?.join("ProtonCordPhoenix"))
}

pub fn phoenix() -> Result<PathBuf> {
    Ok(known("LOCALAPPDATA")?
        .join("DiscordPhoenix")
        .join("app")
        .join("Discord.exe"))
}

/// A fresh, empty home for a test, under `target`.
pub fn test_home(name: &str) -> Result<PathBuf> {
    let home = root().join("target").join("protoncord-test").join(name);
    if home.exists() {
        fs::remove_dir_all(&home)
            .map_err(|error| format!("cannot clear {}: {error}", home.display()))?;
    }
    fs::create_dir_all(&home).map_err(|error| error.to_string())?;
    Ok(home)
}

/// Runs cargo with `args` in the repository.
pub fn cargo(args: &[&str]) -> Result {
    let cargo = env::var_os("CARGO").unwrap_or_else(|| "cargo".into());
    let status = Command::new(cargo)
        .args(args)
        .current_dir(root())
        .status()
        .map_err(|error| format!("cannot run cargo: {error}"))?;
    status
        .success()
        .then_some(())
        .ok_or_else(|| format!("cargo {} failed", args.join(" ")))
}

/// Builds the runtime and plugins. xtask itself is running, so it is left out.
///
/// With `PROTONCORD_PREBUILT` set, nothing is built: the runtime and plugins
/// in `target\release` were built elsewhere (on a build machine) and copied
/// in, and are used as they are.
pub fn build() -> Result {
    if env::var_os("PROTONCORD_PREBUILT").is_some() {
        let host = root().join("target").join("release").join("protoncord_phoenix_host.dll");
        return host
            .is_file()
            .then(|| println!("PROTONCORD_PREBUILT: using the runtime and plugins already in target\\release"))
            .ok_or_else(|| format!("PROTONCORD_PREBUILT is set, but {} is not there", host.display()));
    }
    cargo(&["build", "--release", "--workspace", "--exclude", "xtask"])
}

/// Runs every test except xtask's own.
pub fn test() -> Result {
    cargo(&["test", "--release", "--workspace", "--exclude", "xtask"])
}

/// Writes beside `destination` and renames, so readers never see a partial
/// file.
pub fn replace(destination: &Path, bytes: &[u8]) -> io::Result<()> {
    let partial = destination.with_extension(format!("{}.partial", std::process::id()));
    fs::write(&partial, bytes)?;
    fs::rename(&partial, destination).inspect_err(|_| {
        let _ = fs::remove_file(&partial);
    })
}

/// Copies a folder tree, leaving files that already exist.
pub fn copy_tree(source: &Path, destination: &Path) -> io::Result<()> {
    fs::create_dir_all(destination)?;
    for entry in fs::read_dir(source)? {
        let entry = entry?;
        let target = destination.join(entry.file_name());
        if entry.file_type()?.is_dir() {
            copy_tree(&entry.path(), &target)?;
        } else if !target.exists() {
            fs::copy(entry.path(), target)?;
        }
    }
    Ok(())
}
