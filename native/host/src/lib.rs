#![cfg(windows)]

mod actions;
mod ahead;
mod backdrop;
mod blocked_messages;
mod channels;
mod chat;
mod client;
mod code;
mod commands;
mod compatibility;
mod composer;
mod crash_guard;
mod desktop;
mod devices;
mod drafts;
mod drop_watch;
mod editing;
mod expressions;
mod favorites;
mod focus;
mod fonts;
mod events;
mod header;
mod hover_bar;
mod knowledge;
mod local_messages;
#[cfg(all(test, windows))]
mod mapped;
mod quick_reactions;
mod media;
mod media_guard;
mod member_lists;
mod member_rows;
mod members;
mod message_limit;
mod menus;
mod metrics;
mod navigation;
mod net;
mod notifications;
mod palette;
mod plugins;
mod policy;
mod presealed;
mod presence;
mod probe;
mod lists;
mod overlay;
mod pace;
mod fields;
mod shortcuts;
mod picks;
mod probe_open;
mod programs;
mod profiles;
mod projection;
mod quests;
mod reactions;
mod recipe;
mod theme_edit;
mod render;
mod replies;
mod requests;
mod reveal;
mod sealed;
mod send;
mod send_wait;
mod session;
mod settings;
mod shapes;
mod sounds;
mod spans;
mod sound;
mod sites;
mod spotify;
mod spotify_sync;
mod startup;
mod test_account;
mod test_input;
mod text_size;
mod theme;
mod timeline;
mod translation;
mod tweaks;
mod ui_thread;
mod unfurl;
mod update;
mod uploads;
mod window;

use std::{
    env,
    ffi::c_void,
    fs::{self, File},
    io::{self, Write},
    panic::{AssertUnwindSafe, catch_unwind},
    path::{Path, PathBuf},
    ptr::{null, null_mut},
    sync::{
        Mutex,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    },
    time::{SystemTime, UNIX_EPOCH},
};
use windows_sys::Win32::{
    Foundation::{CloseHandle, HINSTANCE},
    System::{
        LibraryLoader::GetModuleFileNameW,
        Threading::{CreateThread, GetCurrentThread, QueueUserAPC},
    },
};

/// The log, once the worker has opened it.
static LOGGER: std::sync::OnceLock<std::sync::Arc<Logger>> = std::sync::OnceLock::new();

/// Whether `log` writes anywhere yet.
pub(crate) fn log_open() -> bool {
    LOGGER.get().is_some()
}

/// Writes to the log if it is open.
pub(crate) fn log(target: &str, level: &str, message: &str) {
    if let Some(logger) = LOGGER.get() {
        logger.line(target, level, message);
    }
}

/// The first panic message, logged once the log is open.
static PANIC: std::sync::OnceLock<String> = std::sync::OnceLock::new();

/// This DLL's module handle, for finding the runtime directory.
static MODULE: AtomicUsize = AtomicUsize::new(0);
/// The verifier callback and DllMain can both reach initialization. Only the
/// first call performs the pre-entry patches and starts the worker.
static INITIALIZED: AtomicBool = AtomicBool::new(false);

const DLL_PROCESS_ATTACH: u32 = 1;

pub(crate) struct Logger {
    /// The file, and how much has been written to it.
    file: Mutex<(File, u64)>,
}

/// The most one line of the log holds, and the most the log does before it
/// starts over. Plugins write to it too, as much as they like.
const LONGEST_LINE: usize = 2000;
const LARGEST_LOG: u64 = 8 << 20;

impl Logger {
    pub(crate) fn create(home: &Path) -> io::Result<Self> {
        let directory = home.join("logs");
        fs::create_dir_all(&directory)?;
        Ok(Self {
            file: Mutex::new((File::create(directory.join("latest.log"))?, 0)),
        })
    }

    pub(crate) fn line(&self, target: &str, level: &str, message: &str) {
        let timestamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |duration| duration.as_millis());
        if let Ok(mut file) = self.file.lock() {
            let (file, written) = &mut *file;
            let mut end = message.len().min(LONGEST_LINE);
            while !message.is_char_boundary(end) {
                end -= 1;
            }
            let cut = if end < message.len() { " [cut short]" } else { "" };
            let message = message[..end].replace(['\r', '\n'], " ");
            let line = format!("{timestamp} {level:<5} [{target}] {message}{cut}\n");
            if *written + line.len() as u64 > LARGEST_LOG {
                use std::io::Seek;
                let _ = file.set_len(0);
                let _ = file.rewind();
                *written = 0;
            }
            let _ = file.write_all(line.as_bytes());
            let _ = file.flush();
            *written += line.len() as u64;
        }
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn protoncord_phoenix_host_v1() -> u32 {
    protoncord_phoenix_api::ABI_VERSION
}

#[unsafe(no_mangle)]
extern "system" fn DllMain(module: HINSTANCE, reason: u32, _reserved: *mut c_void) -> i32 {
    if reason == DLL_PROCESS_ATTACH {
        initialize(module);
    }
    1
}

fn initialize(module: HINSTANCE) {
    MODULE.store(module as usize, Ordering::Release);
    if INITIALIZED.swap(true, Ordering::AcqRel) || ahead::in_launcher() {
        return;
    }
    timeline::step("loaded");
    // Defer pre-entry patching out of DllMain via a user APC on this same
    // thread. Because the launcher loads this DLL via `QueueUserAPC(LoadLibraryW)`
    // during `LdrInitializeThunk`'s `NtTestAlert`, `KiUserApcDispatcher` calls
    // `NtContinue(ctx, TestAlert=TRUE)` right after `LoadLibraryW` releases
    // the Windows loader lock — so `pre_entry_apc` runs on Phoenix's main
    // thread BEFORE its entry point without holding the loader lock, allowing
    // full multi-threaded scanning and planning with zero deadlock risk.
    // SAFETY: `GetCurrentThread()` is the main thread running `LoadLibraryW`
    // under `NtTestAlert`; `pre_entry_apc` has the `PAPCFUNC` signature.
    let queued = unsafe { QueueUserAPC(Some(pre_entry_apc), GetCurrentThread(), 0) };
    if queued == 0 {
        // Fallback if APC queueing ever fails: stay single-threaded under the
        // loader lock so we never deadlock `LdrInitializeThunk`.
        protoncord_hook::image::set_parallel(false);
        initialize_pre_entry();
    }
}

unsafe extern "system" fn pre_entry_apc(_param: usize) {
    initialize_pre_entry();
}

fn is_subprocess_env(key: &str) -> bool {
    let upper = key.to_ascii_uppercase();
    upper == "DISCORD_DESKTOP_CRASH_HANDLER"
        || upper == "CRASH_REPORTER"
        || upper == "CRASH_PARENT"
        || upper.ends_with("_CRASH_REPORTER")
        || upper.ends_with("_CRASH_PARENT")
        || upper.ends_with("_CRASH_REPORTER_READY")
        || upper.ends_with("_MEDIA_PROCESS")
}

fn is_phoenix_subprocess() -> bool {
    env::vars_os().any(|(key, _)| key.to_str().is_some_and(is_subprocess_env))
        || env::args_os().skip(1).any(|arg| {
            arg.to_str().is_some_and(|text| {
                text.starts_with("--type=")
                    || matches!(
                        text,
                        "discord-media"
                            | "discord-media-video"
                            | "--pipe"
                            | "--video-pipe"
                            | "--phoenix-swap-helper"
                            | "--phoenix-setup-quit"
                            | "--print-voice-engine"
                            | "--uninstall"
                    )
            })
        })
}

fn initialize_pre_entry() {
    // Phoenix 2.0+ re-executes itself for Chromium/CEF helper processes
    // (`--type=gpu-process`, `--type=utility`, `--type=crashpad-handler`, etc.).
    // Never patch hooks or truncate `latest.log` inside a child subprocess.
    if is_phoenix_subprocess() {
        return;
    }
    timeline::step("started");
    // A panic in this DLL is caught and reported. The default hook would
    // print it and may symbolize a backtrace, which loads dbghelp.dll, so
    // record the message only.
    std::panic::set_hook(Box::new(|info| {
        let _ = PANIC.set(info.to_string());
    }));
    if startup::prepare() == crash_guard::Mode::On {
        crash_guard::commit();
        probe::install();
        test_input::install();
        test_account::install();
    }
    timeline::step("ready");
    // SAFETY: starts the background worker thread; runs after pre-entry hooks
    // are in place and without holding the Windows loader lock.
    unsafe {
        let worker = CreateThread(null(), 0, Some(start), null_mut(), 0, null_mut());
        if !worker.is_null() {
            CloseHandle(worker);
        }
    }
}

unsafe extern "system" fn start(_context: *mut c_void) -> u32 {
    let result = catch_unwind(AssertUnwindSafe(run));
    u32::from(!matches!(result, Ok(Ok(()))))
}

/// This DLL's path, or `None` before DllMain has run.
pub(crate) fn module_path() -> Option<PathBuf> {
    let mut path = vec![0u16; 32_768];
    // SAFETY: the buffer is writable for its full length.
    let length = unsafe {
        GetModuleFileNameW(
            MODULE.load(Ordering::Acquire) as HINSTANCE,
            path.as_mut_ptr(),
            path.len() as u32,
        )
    } as usize;
    (length != 0 && length < path.len())
        .then(|| PathBuf::from(String::from_utf16_lossy(&path[..length])))
}

/// Where user content lives: plugins, themes, plugin data and logs.
/// `%APPDATA%\ProtonnCord`, or `PROTONCORD_HOME`.
pub(crate) fn home_directory() -> io::Result<PathBuf> {
    folder("APPDATA")
}

/// Where machine-specific files live: the startup cache and the copies of
/// loaded plugin DLLs. `%LOCALAPPDATA%\ProtonnCord`, or `PROTONCORD_HOME`.
pub(crate) fn local_directory() -> io::Result<PathBuf> {
    folder("LOCALAPPDATA")
}

fn folder(variable: &str) -> io::Result<PathBuf> {
    if let Some(home) = env::var_os("PROTONCORD_HOME") {
        return Ok(PathBuf::from(home));
    }
    env::var_os(variable)
        .map(|root| PathBuf::from(root).join("ProtonnCord"))
        .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, format!("{variable} is not set")))
}

fn run() -> io::Result<()> {
    let local = local_directory()?;
    // A repair must still be able to arrive when a Discord update breaks
    // the settings page, plugin manager or even the entire integration.
    update::start(&local);
    let home = home_directory()?;
    fs::create_dir_all(&home)?;
    let logger = std::sync::Arc::new(Logger::create(&home)?);
    let _ = LOGGER.set(logger.clone());
    if let Some(message) = PANIC.get() {
        logger.line("host", "ERROR", &format!("caught panic: {message}"));
    }
    logger.line(
        "host",
        "INFO",
        &format!(
            "ProtonCord host ABI {}.{} starting",
            protoncord_phoenix_api::ABI_MAJOR,
            protoncord_phoenix_api::ABI_MINOR
        ),
    );
    if startup::prepared() {
        // A competing start can briefly own the state file. Finish the
        // startup marker here only if the pre-entry write did not succeed.
        crash_guard::commit();
    }
    crash_guard::log(&logger);
    startup::log(&logger);
    startup::write_summary(&home);
    if !startup::prepared() {
        // No native integration, policy changes or plugin loading in this
        // process. Only a normal Windows notification and signed updates.
        if env::var_os("PROTONCORD_HOME").is_none() {
            window::wait_for_main_window();
            startup::notify();
        }
        return Ok(());
    }
    media_guard::start();
    startup::flush_cache();
    // A search of all of Phoenix's data (instant when cached by build key):
    // nothing waits for it.
    if settings::is_available() && settings::developer_icon() == 0 {
        let _ = std::thread::Builder::new()
            .name("protoncord-icons".into())
            .spawn(|| {
                settings::find_icons();
                startup::save_developer_icon(settings::developer_icon());
            });
    }
    // Until this loads, the send gates treat every conversation as protected.
    policy::load(
        &home
            .join("data")
            .join("protoncord-host")
            .join("protected-conversations.txt"),
    );
    if let Some(problem) = policy::problem() {
        logger.line(
            "send",
            "ERROR",
            &format!("protected conversations unavailable, refusing all sends: {problem}"),
        );
    }
    let (plugins_folder, themes_folder) = (home.join("plugins"), home.join("themes"));
    settings::set_folders(&plugins_folder, &themes_folder);

    let window = window::wait_for_main_window();
    logger.line("host", "INFO", "Phoenix main window is ready");
    drop_watch::watch();
    ahead::watch();
    startup::notify();
    shortcuts::watch_restart();
    settings::watch_themes();
    // The check calls Phoenix's allocator, so it waits until Phoenix has
    // started.
    if env::var_os("PROTONCORD_VERIFY_SIDEBAR").is_some() {
        if settings::verify_sidebar_entries() {
            logger.line(
                "settings",
                "INFO",
                "verified native sidebar entries: ProtonnCord / Plugins / Themes / Diagnostics",
            );
        } else {
            logger.line(
                "settings",
                "ERROR",
                "native sidebar entry verification failed",
            );
        }
    }
    let paths = plugins::Paths {
        plugins: plugins_folder,
        data: home.join("data"),
        shadow: local.join("cache").join("plugins"),
        runner: protoncord_sandbox::outside::runner_beside(&module_path().unwrap_or_default()),
    };
    plugins::start(paths, window, logger.clone()).inspect_err(|error| {
        logger.line("host", "ERROR", &format!("plugin manager failed: {error}"));
    })?;
    logger.line(
        "host",
        "INFO",
        "plugin manager is watching the plugins folder",
    );
    Ok(())
}

/// The Windows Phoenix builds on this machine the search is tested
/// against: the reference builds, the last 2.0.100863 Discord kept, the
/// installed Discord, and the one `PROTONCORD_PHOENIX` names.
#[cfg(test)]
pub(crate) fn windows_builds() -> Vec<std::path::PathBuf> {
    let backup = std::env::var_os("USERPROFILE").map(|home| {
        std::path::PathBuf::from(home)
            .join(".protonncord/phoenix-backup/2.0.100863-development/DiscordDevelopment.exe")
    });
    let named = std::env::var_os("PROTONCORD_PHOENIX").map(std::path::PathBuf::from);
    let mut builds: Vec<_> = protoncord_hook::builds::all()
        .into_iter()
        .filter(|(target, _)| target == "win-x64")
        .map(|(_, path)| path)
        .chain(backup.filter(|path| path.is_file()))
        .chain(protoncord_hook::builds::installed())
        .collect();
    builds.extend(named.filter(|path| !builds.contains(path)));
    builds
}
