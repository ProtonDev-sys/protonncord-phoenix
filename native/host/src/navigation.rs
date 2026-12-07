//! `protoncord.navigation`: the channel the user has open, and the channel
//! Phoenix opens when it starts.
//!
//! Phoenix keeps where the user is in its client (`libdiscord`): every way
//! of opening a channel or a DM, a click in the channel list, the DM list,
//! the server list, a link or a search result, ends in one client
//! operation, `fn(&Arc<Client>, channel, primary: bool, source: u8, jump:
//! Option<MessageId>)`. It is the only function that logs `history: opened
//! for a jump`. `primary` is false for a channel opened beside the main
//! view. The tweak hooks it to learn the channel open in the main view, and
//! keeps the client it was last given, so `protoncord.chat` can open a
//! channel through the same operation (see [`open`]).
//!
//! Phoenix takes a `discord://` link on its command line
//! (`--url -- discord://-/channels/@me/<channel>`) and opens it once it has
//! signed in, through its own link handling: the same path a second launch
//! hands to the running app. `@me` works for a server's channel as well. A
//! start channel is put on the command line Phoenix reads, through its
//! import of `GetCommandLineW`, while the plugin that asked for it is
//! switched on.

use crate::{sites::Site, tweaks::Tweak};
use protoncord_hook::Image;
use protoncord_phoenix_api::{ERROR, NOT_FOUND, OK, Status, UNSUPPORTED};
use std::{
    fs,
    path::{Path, PathBuf},
    sync::{
        Mutex, OnceLock, PoisonError,
        atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering},
        mpsc::{self, SyncSender},
    },
};

/// Logged by the client's channel operation when it opens a channel at a
/// message.
const JUMP_LOG: &[u8] = b"history: opened for a jump";
const COMMAND_LINE_IMPORT: (&str, &str) = ("KERNEL32.dll", "GetCommandLineW");
/// The host's own file for the start channel, under its data folder.
const START_FILE: &str = "start-channel.txt";

pub(crate) const TWEAK: Tweak = Tweak {
    title: "Navigation",
    sites: &["navigation_open_channel", "navigation_command_line"],
    find,
    check,
    install,
};

/// The trampoline to the channel operation.
static ORIGINAL: AtomicUsize = AtomicUsize::new(0);
/// The channel operation itself, hooked: calling it is noted as Phoenix's
/// own calls are.
static OPERATION: AtomicUsize = AtomicUsize::new(0);
/// The `ArcInner` of the client the operation was last given, or 0.
static CLIENT: AtomicUsize = AtomicUsize::new(0);
/// The channel the user has open in the main view, or 0.
static CURRENT: AtomicU64 = AtomicU64::new(0);
static INSTALLED: AtomicBool = AtomicBool::new(false);
/// The command line Phoenix reads when a start channel is on it.
static COMMAND_LINE: OnceLock<Vec<u16>> = OnceLock::new();

fn select_functions(image: &Image) -> Vec<usize> {
    let mut found: Vec<usize> = image
        .lea_references(&image.find_data(JUMP_LOG))
        .into_iter()
        .filter_map(|(_, site)| image.function(site))
        .map(|(start, _)| start)
        .collect();
    found.sort_unstable();
    found.dedup();
    found
}

fn find(image: &Image) -> Vec<Site> {
    let select = match select_functions(image)[..] {
        [function] => Ok(function),
        ref found => Err(format!("found {} functions that open a channel at a message, not 1", found.len())),
    };
    let (dll, name) = COMMAND_LINE_IMPORT;
    let import = image.find_import(dll, name).ok_or_else(|| format!("Phoenix does not import {name}"));
    vec![select, import]
}

fn check(image: &Image, sites: &[usize]) -> Result<(), String> {
    let &[select, import] = sites else { return Err("two sites are needed".into()) };
    if image.function(select).map(|(start, _)| start) != Some(select)
        || crate::code::loads_text(image, select, JUMP_LOG).is_none()
    {
        return Err("the channel operation changed".into());
    }
    let (dll, name) = COMMAND_LINE_IMPORT;
    if image.find_import(dll, name) != Some(import) {
        return Err(format!("the import slot of {name} moved"));
    }
    Ok(())
}

unsafe fn install(image: &Image, sites: &[usize]) -> Result<(), String> {
    // SAFETY: the caller guarantees no thread runs the function; the entry
    // keeps every register and argument.
    let original = unsafe { protoncord_hook::hook(image, sites[0], select_entry as *const () as usize)? };
    ORIGINAL.store(original, Ordering::Release);
    OPERATION.store(sites[0], Ordering::Release);
    INSTALLED.store(true, Ordering::Release);
    if let Some(line) = start_command_line() {
        let _ = COMMAND_LINE.set(line);
        // SAFETY: the detour has the function's signature, and the slot is
        // written whole before Phoenix's entry point reads it.
        unsafe { image.patch(sites[1], &(command_line as *const () as usize).to_le_bytes())? };
    }
    Ok(())
}

/// Saves the volatile registers, calls [`noted`] with the entry's `rcx`,
/// `rdx` and `r8`, puts them back and goes on to the original.
#[unsafe(naked)]
unsafe extern "C" fn select_entry() {
    std::arch::naked_asm!(
        "push rcx", "push rdx", "push r8", "push r9", "push rax", "push r10", "push r11",
        "sub rsp, 0x60",
        "movdqu [rsp+0x20], xmm0", "movdqu [rsp+0x30], xmm1", "movdqu [rsp+0x40], xmm2", "movdqu [rsp+0x50], xmm3",
        "call {noted}",
        "movdqu xmm0, [rsp+0x20]", "movdqu xmm1, [rsp+0x30]", "movdqu xmm2, [rsp+0x40]", "movdqu xmm3, [rsp+0x50]",
        "add rsp, 0x60",
        "pop r11", "pop r10", "pop rax", "pop r9", "pop r8", "pop rdx", "pop rcx",
        "jmp qword ptr [rip + {original}]",
        noted = sym noted,
        original = sym ORIGINAL,
    )
}

/// Phoenix opens a channel, on its UI thread. Never blocks.
extern "C" fn noted(client: usize, channel: u64, primary: usize) {
    let _ = std::panic::catch_unwind(|| {
        // `client` is an `&Arc<Client>`: the word it points at is the
        // `ArcInner`.
        if let Some(arc) = protoncord_hook::memory::read_usize(client).filter(|&arc| live_arc(arc)) {
            CLIENT.store(arc, Ordering::Release);
        }
        if primary & 0xff == 1 && channel != 0 && CURRENT.swap(channel, Ordering::AcqRel) != channel {
            tell_watchers(channel);
        }
    });
}

/// Whether `arc` reads as an `ArcInner`: counts that a live `Arc` has.
fn live_arc(arc: usize) -> bool {
    arc >= 0x10000
        && arc % 8 == 0
        && protoncord_hook::memory::read(arc, 16).is_some_and(|counts| {
            let strong = usize::from_le_bytes(counts[..8].try_into().unwrap_or_default());
            let weak = usize::from_le_bytes(counts[8..].try_into().unwrap_or_default());
            (1..1 << 32).contains(&strong) && (1..1 << 32).contains(&weak)
        })
}

/// What the operation is told of where the user opened the channel from:
/// nothing, as Phoenix's own wrappers say.
const SOURCE_NONE: u8 = 0xff;

/// `fn(&Arc<Client>, channel, primary, source, jump: Option<MessageId>)`,
/// the option passed as its tag and value.
type Operation = unsafe extern "C" fn(*const usize, u64, u8, u8, u64, u64);

/// On Phoenix's UI thread: opens `channel` in the main view, at `message`
/// or at its newest messages for 0, as a link or a reply's jump does.
pub(crate) fn open(channel: u64, message: u64) -> Result<(), &'static str> {
    let operation = OPERATION.load(Ordering::Acquire);
    if operation == 0 {
        return Err("this Phoenix has no channel operation");
    }
    let arc = CLIENT.load(Ordering::Acquire);
    if arc == 0 || !live_arc(arc) {
        return Err("Phoenix has not opened a channel yet");
    }
    // A clone of the client for the call, so it outlives whatever the
    // operation does.
    // SAFETY: `arc` is a live `ArcInner`; its strong count is its first word.
    let strong = unsafe { &*(arc as *const AtomicUsize) };
    strong.fetch_add(1, Ordering::Relaxed);
    let client = arc;
    let (tag, id) = if message == 0 { (0, 0) } else { (1, message) };
    // SAFETY: the operation found and checked at install, with its
    // arguments: the client, the channel, the main view, no source and the
    // message to open at.
    unsafe {
        let operation: Operation = std::mem::transmute(operation);
        operation(&raw const client, channel, 1, SOURCE_NONE, tag, id);
    }
    // Gives the clone back. Phoenix still holds the client, so this is never
    // the last; were it, the client is kept rather than freed without its
    // destructor.
    let mut count = strong.load(Ordering::Relaxed);
    while count > 1 {
        match strong.compare_exchange_weak(count, count - 1, Ordering::Release, Ordering::Relaxed) {
            Ok(_) => break,
            Err(now) => count = now,
        }
    }
    Ok(())
}

/// Phoenix's command line with the start channel's link after it.
unsafe extern "system" fn command_line() -> *const u16 {
    COMMAND_LINE.get().map_or(std::ptr::null(), |line| line.as_ptr())
}

/// Whether this Phoenix has the channel operation.
pub(crate) fn installed() -> bool {
    INSTALLED.load(Ordering::Acquire)
}

/// The channel the user has open, if Phoenix has opened one.
pub(crate) fn current() -> Result<u64, Status> {
    if !installed() {
        return Err(UNSUPPORTED);
    }
    match CURRENT.load(Ordering::Acquire) {
        0 => Err(NOT_FOUND),
        channel => Ok(channel),
    }
}

/// Hands the channel the user opened to one plugin; `None` once the plugin
/// takes no more.
pub(crate) type Deliver = Box<dyn Fn(u64) -> Option<()> + Send>;

struct Watcher {
    owner: u64,
    sender: SyncSender<u64>,
}

static WATCHERS: Mutex<Vec<Watcher>> = Mutex::new(Vec::new());

/// Replaces one plugin generation's watch: `deliver` is called on a thread
/// of its own with each channel the user opens, first with the one open now.
pub(crate) fn watch(owner: u64, deliver: Deliver) -> Status {
    if !installed() {
        return UNSUPPORTED;
    }
    let (sender, receiver) = mpsc::sync_channel::<u64>(64);
    let spawned = std::thread::Builder::new().name("protoncord-navigation".into()).spawn(move || {
        for channel in receiver {
            if deliver(channel).is_none() {
                break;
            }
        }
    });
    if spawned.is_err() {
        return ERROR;
    }
    let mut watchers = WATCHERS.lock().unwrap_or_else(PoisonError::into_inner);
    let now = CURRENT.load(Ordering::Acquire);
    if now != 0 {
        let _ = sender.try_send(now);
    }
    watchers.retain(|watcher| watcher.owner != owner);
    watchers.push(Watcher { owner, sender });
    OK
}

fn tell_watchers(channel: u64) {
    let watchers = WATCHERS.lock().unwrap_or_else(PoisonError::into_inner);
    for watcher in watchers.iter() {
        // A plugin 64 channels behind misses the newest; Phoenix never waits.
        let _ = watcher.sender.try_send(channel);
    }
}

/// Ends one plugin generation's watch. Its thread ends with the channel.
pub(crate) fn revoke(owner: u64) {
    WATCHERS.lock().unwrap_or_else(PoisonError::into_inner).retain(|watcher| watcher.owner != owner);
}

fn start_file(data: &Path) -> PathBuf {
    data.join("protoncord-host").join(START_FILE)
}

/// Sets, or with 0 clears, the channel Phoenix opens when it next starts,
/// for the plugin `plugin`. It stays until changed, and is used only while
/// that plugin is switched on.
pub(crate) fn set_start_channel(data: &Path, plugin: &str, channel: u64) -> Status {
    let path = start_file(data);
    let written = if channel == 0 {
        match fs::read_to_string(&path) {
            // Another plugin's request is not this one's to clear.
            Ok(text) if parse_start(&text).is_some_and(|(owner, _)| owner != plugin) => Ok(()),
            Ok(_) => fs::remove_file(&path),
            Err(_) => Ok(()),
        }
    } else {
        fs::create_dir_all(path.parent().unwrap_or(data)).and_then(|()| fs::write(&path, format!("{plugin} {channel}\n")))
    };
    if written.is_ok() { OK } else { ERROR }
}

fn parse_start(text: &str) -> Option<(&str, u64)> {
    let (plugin, channel) = text.trim().split_once(' ')?;
    let channel = channel.trim().parse().ok().filter(|&channel| channel != 0)?;
    Some((plugin, channel))
}

/// Whether the plugin `id` in `plugins` is switched on.
fn plugin_on(plugins: &Path, id: &str) -> bool {
    let Ok(folders) = fs::read_dir(plugins) else { return false };
    folders.flatten().any(|folder| {
        fs::read(folder.path().join("plugin.json"))
            .ok()
            .and_then(|bytes| serde_json::from_slice::<serde_json::Value>(&bytes).ok())
            .is_some_and(|manifest| manifest["id"] == id && manifest["enabled"] == true)
    })
}

/// The command line Phoenix should read, if a switched-on plugin asked for
/// a start channel and Phoenix was not started for something else.
fn start_command_line() -> Option<Vec<u16>> {
    let home = crate::home_directory().ok()?;
    let text = fs::read_to_string(start_file(&home.join("data"))).ok()?;
    let (plugin, channel) = parse_start(&text)?;
    if !plugin_on(&home.join("plugins"), plugin) {
        return None;
    }
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetCommandLineW() -> *const u16;
    }
    // SAFETY: the process's own command line, NUL-terminated.
    let original = unsafe { GetCommandLineW() };
    if original.is_null() {
        return None;
    }
    // SAFETY: as above.
    let length = (0..).take_while(|&index| unsafe { *original.add(index) } != 0).count();
    // SAFETY: as above.
    let original = unsafe { std::slice::from_raw_parts(original, length) };
    with_start_channel(&String::from_utf16_lossy(original), channel).map(|line| line.encode_utf16().chain([0]).collect())
}

/// `line` with a link to `channel` after it, unless Phoenix was started to
/// open a link or share something.
fn with_start_channel(line: &str, channel: u64) -> Option<String> {
    let lower = line.to_ascii_lowercase();
    if lower.contains("discord://") || lower.contains("--url") || lower.contains("--share-") {
        return None;
    }
    Some(format!("{line} --url -- discord://-/channels/@me/{channel}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_start_channel_follows_the_command_line() {
        assert_eq!(
            with_start_channel("\"C:\\Discord.exe\" --multi-instance", 42).as_deref(),
            Some("\"C:\\Discord.exe\" --multi-instance --url -- discord://-/channels/@me/42")
        );
        // A link or a share Phoenix was started for comes first.
        assert_eq!(with_start_channel("Discord.exe discord://-/channels/1/2", 42), None);
        assert_eq!(with_start_channel("Discord.exe --url -- x", 42), None);
        assert_eq!(with_start_channel("Discord.exe --share-text hi", 42), None);
    }

    #[test]
    fn the_start_file_names_its_plugin() {
        assert_eq!(parse_start("protonncord.keep-current-channel 123\n"), Some(("protonncord.keep-current-channel", 123)));
        assert_eq!(parse_start("protonncord.keep-current-channel 0"), None);
        assert_eq!(parse_start("nonsense"), None);
    }

    #[test]
    fn a_plugin_clears_only_its_own_start_channel() {
        let data = std::env::temp_dir().join(format!("protoncord-navigation-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&data);
        assert_eq!(set_start_channel(&data, "a", 5), OK);
        assert_eq!(set_start_channel(&data, "b", 0), OK);
        assert_eq!(fs::read_to_string(start_file(&data)).unwrap(), "a 5\n");
        assert_eq!(set_start_channel(&data, "a", 0), OK);
        assert!(!start_file(&data).exists());
        let _ = fs::remove_dir_all(&data);
    }

    #[test]
    fn only_a_switched_on_plugin_counts() {
        let plugins = std::env::temp_dir().join(format!("protoncord-navigation-plugins-{}", std::process::id()));
        let _ = fs::remove_dir_all(&plugins);
        fs::create_dir_all(plugins.join("one")).unwrap();
        fs::write(plugins.join("one").join("plugin.json"), r#"{"id":"x.one","enabled":true}"#).unwrap();
        fs::create_dir_all(plugins.join("two")).unwrap();
        fs::write(plugins.join("two").join("plugin.json"), r#"{"id":"x.two","enabled":false}"#).unwrap();
        assert!(plugin_on(&plugins, "x.one"));
        assert!(!plugin_on(&plugins, "x.two"));
        assert!(!plugin_on(&plugins, "x.three"));
        let _ = fs::remove_dir_all(&plugins);
    }

    /// Finds the sites in the installed Phoenix and in every kept build.
    #[test]
    #[ignore = "reads whole Phoenix builds; run with --ignored"]
    fn finds_the_channel_operation_in_every_build() {
        let mut paths: Vec<PathBuf> = protoncord_hook::builds::all()
            .into_iter()
            .filter(|(target, _)| target == "win-x64")
            .map(|(_, path)| path)
            .collect();
        if let Some(local) = std::env::var_os("LOCALAPPDATA") {
            paths.push(Path::new(&local).join("DiscordPhoenix").join("app").join("Discord.exe"));
        }
        for path in paths.into_iter().filter(|path| path.exists()) {
            let image = Image::open(&path, None).unwrap();
            let sites: Vec<usize> =
                find(&image).into_iter().collect::<Result<_, _>>().unwrap_or_else(|why| panic!("{}: {why}", path.display()));
            check(&image, &sites).unwrap_or_else(|why| panic!("{}: {why}", path.display()));
        }
    }
}
