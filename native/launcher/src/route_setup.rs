//! Installs and removes the IFEO debugger routes that start Discord with
//! ProtonnCord. Windows reads them only when a process is created.
//!
//! Discord's own install keeps Phoenix in a folder per build
//! (`<root>\phoenix-<version>\Discord.exe`) and starts it from a launcher whose
//! path its updates keep (`<root>\Discord.exe`), so it is routed at the
//! launcher and needs nothing done when Discord updates. The standalone
//! build keeps one folder and is routed at its executable.

use protoncord_hook::location;
use std::{
    env,
    ffi::{OsStr, OsString},
    io,
    mem::{size_of, size_of_val, zeroed},
    os::windows::ffi::OsStrExt,
    path::{Path, PathBuf},
    ptr::{null, null_mut},
};
use windows_sys::Win32::{
    Foundation::{CloseHandle, ERROR_FILE_NOT_FOUND, ERROR_SUCCESS, WAIT_FAILED},
    Storage::FileSystem::DELETE,
    System::{
        Registry::{
            HKEY, HKEY_LOCAL_MACHINE, KEY_ENUMERATE_SUB_KEYS, KEY_QUERY_VALUE, KEY_SET_VALUE,
            KEY_WOW64_64KEY, REG_DWORD, REG_OPTION_NON_VOLATILE, REG_SZ, RegCloseKey,
            RegCreateKeyExW, RegDeleteTreeW, RegDeleteValueW, RegOpenKeyExW, RegQueryInfoKeyW,
            RegQueryValueExW, RegSetValueExW,
        },
        Threading::{GetExitCodeProcess, INFINITE, WaitForSingleObject},
    },
    UI::{
        Shell::{SEE_MASK_NOCLOSEPROCESS, SHELLEXECUTEINFOW, ShellExecuteExW},
        WindowsAndMessaging::SW_HIDE,
    },
};

const IFEO_BASE: &str =
    r"SOFTWARE\Microsoft\Windows NT\CurrentVersion\Image File Execution Options";
/// The route on a Phoenix executable.
const FILTER: &str = "ProtonnCordPhoenix";
/// The route on the launcher of Discord's own install.
const LAUNCHER_FILTER: &str = "ProtonnCordLauncher";
const FILTERS: [&str; 2] = [FILTER, LAUNCHER_FILTER];
const OWNER: &str = "ProtonnCordOwnerPath";
const OWNED_USE_FILTER: &str = "ProtonnCordOwnedUseFilter";

fn ifeo_key_for(image: &Path) -> io::Result<(String, String)> {
    let exe = image
        .file_name()
        .and_then(|name| name.to_str())
        .filter(|name| crate::is_phoenix_executable(name))
        .ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::InvalidInput,
                "route target is not a known Discord Phoenix executable",
            )
        })?;
    Ok((exe.to_owned(), ifeo_of(exe)))
}

fn ifeo_of(exe: &str) -> String {
    format!(r"{IFEO_BASE}\{exe}")
}

enum Action {
    Install {
        phoenix: PathBuf,
        launcher: PathBuf,
        host: PathBuf,
    },
    Uninstall {
        phoenix: PathBuf,
    },
}

pub(crate) fn dispatch(args: &[OsString]) -> Option<Result<(), String>> {
    let command = args.first()?.to_string_lossy();
    let elevated = args.iter().any(|arg| arg == "--elevated");
    // For an update, which changes nothing here and must never ask.
    let quiet = args.iter().any(|arg| arg == "--no-elevate");
    let value = |flag: &str| {
        args.iter()
            .position(|arg| arg == flag)
            .and_then(|i| args.get(i + 1))
            .map(PathBuf::from)
            .ok_or_else(|| format!("{flag} needs a path"))
    };
    let action = match command.as_ref() {
        "install-route" => match (value("--phoenix"), value("--launcher"), value("--host")) {
            (Ok(phoenix), Ok(launcher), Ok(host)) => Action::Install {
                phoenix,
                launcher,
                host,
            },
            (Err(e), _, _) | (_, Err(e), _) | (_, _, Err(e)) => return Some(Err(e)),
        },
        "uninstall-route" => match value("--phoenix") {
            Ok(phoenix) => Action::Uninstall { phoenix },
            Err(e) => return Some(Err(e)),
        },
        _ => return None,
    };
    let result = perform(&action);
    Some(match result {
        Ok(()) => Ok(()),
        Err(error) if !elevated && !quiet && error.kind() == io::ErrorKind::PermissionDenied => elevate(args),
        Err(error) => Err(error.to_string()),
    })
}

fn perform(action: &Action) -> io::Result<()> {
    match action {
        Action::Install {
            phoenix,
            launcher,
            host,
        } => install(phoenix, launcher, host),
        Action::Uninstall { phoenix } => uninstall(phoenix),
    }
}

fn dos_path(path: &Path) -> io::Result<PathBuf> {
    let path = path.canonicalize()?;
    let text = path
        .to_str()
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "path is not Unicode"))?;
    Ok(PathBuf::from(text.strip_prefix(r"\\?\").unwrap_or(text)))
}

/// One route: a filter under the IFEO key of an executable's name that
/// matches one full path and names the debugger Windows starts instead.
struct Route {
    image: PathBuf,
    filter: &'static str,
    debugger: String,
}

/// The route that starts `phoenix` with the runtime `host` names, through
/// the router `launcher`.
fn route_for(phoenix: &Path, launcher: &Path, host: &Path) -> io::Result<Route> {
    let phoenix = dos_path(phoenix)?;
    ifeo_key_for(&phoenix)?;
    let (launcher, host) = (quote(&dos_path(launcher)?), quote(&dos_path(host)?));
    Ok(match location::launcher_for(&phoenix) {
        Some(discord) => Route {
            image: dos_path(&discord)?,
            filter: LAUNCHER_FILTER,
            debugger: format!("{launcher} --ifeo-launcher {host}"),
        },
        None => Route {
            image: phoenix,
            filter: FILTER,
            debugger: format!("{launcher} --ifeo {host}"),
        },
    })
}

fn install(phoenix: &Path, launcher: &Path, host: &Path) -> io::Result<()> {
    let route = route_for(phoenix, launcher, host)?;
    if routed(&route)? {
        return Ok(());
    }
    write(&route)?;
    // While allowed to: the routes this one replaces, and routes to a
    // Discord that is gone.
    tidy(&route);
    Ok(())
}

/// Whether the route is already exactly this one. Anyone may read it, so
/// installing over an unchanged route needs no administrator.
fn routed(route: &Route) -> io::Result<bool> {
    let (_, ifeo) = ifeo_key_for(&route.image)?;
    let Some(root) = Key::open_optional(HKEY_LOCAL_MACHINE, &ifeo, KEY_QUERY_VALUE)? else {
        return Ok(false);
    };
    let Some(filter) = Key::open_optional(root.0, route.filter, KEY_QUERY_VALUE)? else {
        return Ok(false);
    };
    let is = |name: &str, wanted: &OsStr| filter.string(name).map(|value| value.as_deref() == Some(wanted));
    let mut same = root.dword("UseFilter")? == Some(1)
        && is(OWNER, route.image.as_os_str())?
        && is("FilterFullPath", route.image.as_os_str())?
        && is("Debugger", OsStr::new(&route.debugger))?;
    for name in ["GlobalFlag", "VerifierFlags", "VerifierDlls"] {
        same &= filter.string(name)?.is_none();
    }
    Ok(same)
}

fn write(route: &Route) -> io::Result<()> {
    let (exe, ifeo) = ifeo_key_for(&route.image)?;
    let root = Key::create(HKEY_LOCAL_MACHINE, &ifeo)?;
    if root.dword("UseFilter")?.is_none() {
        root.set_dword(OWNED_USE_FILTER, 1)?;
        root.set_dword("UseFilter", 1)?;
    } else if root.dword("UseFilter")? != Some(1) {
        return Err(io::Error::other(format!(
            "{exe} has an incompatible IFEO UseFilter"
        )));
    }
    let filter = Key::create(root.0, route.filter)?;
    // A route to a Discord that is gone is taken over.
    if let Some(owner) = filter.string(OWNER)?
        && !same_path(Path::new(&owner), &route.image)
        && Path::new(&owner).exists()
    {
        return Err(io::Error::other(
            "another ProtonnCord route owns this IFEO filter",
        ));
    }
    filter.set_string(OWNER, route.image.as_os_str())?;
    filter.set_string("FilterFullPath", route.image.as_os_str())?;
    filter.set_string("Debugger", OsStr::new(&route.debugger))?;
    for name in ["GlobalFlag", "VerifierFlags", "VerifierDlls"] {
        delete_value(filter.0, name)?;
    }
    Ok(())
}

/// Takes away ProtonnCord's other routes that `kept` makes unneeded: those
/// on a file that is gone (a Discord uninstalled, or a build Discord's
/// updater removed), and, for a route on Discord's launcher, those on the
/// builds that launcher starts. Best effort.
fn tidy(kept: &Route) {
    for &exe in location::EXECUTABLES {
        let ifeo = ifeo_of(exe);
        for filter in FILTERS {
            let _ = remove_filter(&ifeo, filter, |owner| {
                if filter == kept.filter && same_path(owner, &kept.image) {
                    return false;
                }
                !owner.exists()
                    || (kept.filter == LAUNCHER_FILTER
                        && location::launcher_path_for(owner).is_some_and(|launcher| same_path(&launcher, &kept.image)))
            });
        }
    }
}

fn uninstall(phoenix: &Path) -> io::Result<()> {
    let phoenix = dos_path(phoenix).unwrap_or_else(|_| phoenix.to_owned());
    let (_, ifeo) = ifeo_key_for(&phoenix)?;
    remove_filter(&ifeo, FILTER, |owner| same_path(owner, &phoenix))?;
    // A route left on another executable name in the same folder, should
    // Discord have renamed its executable.
    if let Some(folder) = phoenix.parent() {
        for &exe in location::EXECUTABLES {
            let _ = remove_filter(&ifeo_of(exe), FILTER, |owner| {
                owner.parent().is_some_and(|parent| same_path(parent, folder))
            });
        }
    }
    // Discord's own install: the route on its launcher, and any left on
    // one of its builds.
    if let Some(discord) = location::launcher_path_for(&phoenix) {
        let (_, launcher_ifeo) = ifeo_key_for(&discord)?;
        remove_filter(&launcher_ifeo, LAUNCHER_FILTER, |owner| same_path(owner, &discord))?;
        let _ = remove_filter(&ifeo, FILTER, |owner| {
            location::launcher_path_for(owner).is_some_and(|launcher| same_path(&launcher, &discord))
        });
    }
    Ok(())
}

/// Removes ProtonnCord's `filter` under `ifeo` if `remove` says so of the
/// path it routes. Only looks, which needs no administrator, unless there is
/// something to remove. A filter that names no owner is not ProtonnCord's
/// to remove.
fn remove_filter(ifeo: &str, filter: &str, remove: impl Fn(&Path) -> bool) -> io::Result<()> {
    {
        let Some(root) = Key::open_optional(HKEY_LOCAL_MACHINE, ifeo, KEY_QUERY_VALUE)? else {
            return Ok(());
        };
        let Some(key) = Key::open_optional(root.0, filter, KEY_QUERY_VALUE)? else {
            return Ok(());
        };
        match key.string(OWNER)? {
            Some(owner) if remove(Path::new(&owner)) => {}
            _ => return Ok(()),
        }
    }
    let Some(root) = Key::open_optional(
        HKEY_LOCAL_MACHINE,
        ifeo,
        DELETE | KEY_QUERY_VALUE | KEY_SET_VALUE | KEY_ENUMERATE_SUB_KEYS,
    )?
    else {
        return Ok(());
    };
    win32(unsafe { RegDeleteTreeW(root.0, wide(filter).as_ptr()) })?;
    if root.subkey_count()? == 0 && root.dword(OWNED_USE_FILTER)? == Some(1) {
        delete_value(root.0, "UseFilter")?;
        delete_value(root.0, OWNED_USE_FILTER)?;
    }
    Ok(())
}

fn same_path(left: &Path, right: &Path) -> bool {
    left.as_os_str()
        .to_string_lossy()
        .eq_ignore_ascii_case(&right.as_os_str().to_string_lossy())
}

struct Key(HKEY);
impl Key {
    fn create(parent: HKEY, path: &str) -> io::Result<Self> {
        let mut key = null_mut();
        win32(unsafe {
            RegCreateKeyExW(
                parent,
                wide(path).as_ptr(),
                0,
                null(),
                REG_OPTION_NON_VOLATILE,
                KEY_SET_VALUE | KEY_QUERY_VALUE | KEY_ENUMERATE_SUB_KEYS | KEY_WOW64_64KEY,
                null(),
                &mut key,
                null_mut(),
            )
        })?;
        Ok(Self(key))
    }
    fn open_optional(parent: HKEY, path: &str, access: u32) -> io::Result<Option<Self>> {
        let mut key = null_mut();
        let result = unsafe {
            RegOpenKeyExW(
                parent,
                wide(path).as_ptr(),
                0,
                access | KEY_WOW64_64KEY,
                &mut key,
            )
        };
        if result == ERROR_FILE_NOT_FOUND {
            return Ok(None);
        }
        win32(result)?;
        Ok(Some(Self(key)))
    }
    fn set_dword(&self, name: &str, value: u32) -> io::Result<()> {
        win32(unsafe {
            RegSetValueExW(
                self.0,
                wide(name).as_ptr(),
                0,
                REG_DWORD,
                (&value as *const u32).cast(),
                4,
            )
        })
    }
    fn set_string(&self, name: &str, value: &OsStr) -> io::Result<()> {
        let value = wide(value);
        win32(unsafe {
            RegSetValueExW(
                self.0,
                wide(name).as_ptr(),
                0,
                REG_SZ,
                value.as_ptr().cast(),
                size_of_val(value.as_slice()) as u32,
            )
        })
    }
    fn dword(&self, name: &str) -> io::Result<Option<u32>> {
        let mut value = 0u32;
        let mut size = 4u32;
        let result = unsafe {
            RegQueryValueExW(
                self.0,
                wide(name).as_ptr(),
                null(),
                null_mut(),
                (&mut value as *mut u32).cast(),
                &mut size,
            )
        };
        if result == ERROR_FILE_NOT_FOUND {
            return Ok(None);
        }
        win32(result)?;
        Ok(Some(value))
    }
    fn string(&self, name: &str) -> io::Result<Option<OsString>> {
        let mut size = 0u32;
        let result = unsafe {
            RegQueryValueExW(
                self.0,
                wide(name).as_ptr(),
                null(),
                null_mut(),
                null_mut(),
                &mut size,
            )
        };
        if result == ERROR_FILE_NOT_FOUND {
            return Ok(None);
        }
        win32(result)?;
        let mut value = vec![0u16; (size as usize / 2).max(1)];
        win32(unsafe {
            RegQueryValueExW(
                self.0,
                wide(name).as_ptr(),
                null(),
                null_mut(),
                value.as_mut_ptr().cast(),
                &mut size,
            )
        })?;
        if value.last() == Some(&0) {
            value.pop();
        }
        Ok(Some(OsString::from_wide(&value)))
    }
    fn subkey_count(&self) -> io::Result<u32> {
        let mut count = 0;
        win32(unsafe {
            RegQueryInfoKeyW(
                self.0,
                null_mut(),
                null_mut(),
                null(),
                &mut count,
                null_mut(),
                null_mut(),
                null_mut(),
                null_mut(),
                null_mut(),
                null_mut(),
                null_mut(),
            )
        })?;
        Ok(count)
    }
}
impl Drop for Key {
    fn drop(&mut self) {
        unsafe {
            RegCloseKey(self.0);
        }
    }
}

fn quote(path: &Path) -> String {
    format!("\"{}\"", path.display().to_string().replace('"', "\\\""))
}
fn wide(value: impl AsRef<OsStr>) -> Vec<u16> {
    value.as_ref().encode_wide().chain([0]).collect()
}
fn win32(result: u32) -> io::Result<()> {
    if result == ERROR_SUCCESS {
        Ok(())
    } else {
        Err(io::Error::from_raw_os_error(result as i32))
    }
}
fn delete_value(key: HKEY, name: &str) -> io::Result<()> {
    let result = unsafe { RegDeleteValueW(key, wide(name).as_ptr()) };
    if result == ERROR_SUCCESS || result == ERROR_FILE_NOT_FOUND {
        Ok(())
    } else {
        Err(io::Error::from_raw_os_error(result as i32))
    }
}

fn elevate(args: &[OsString]) -> Result<(), String> {
    let exe = env::current_exe().map_err(|e| e.to_string())?;
    let parameters = args
        .iter()
        .map(|arg| format!("\"{}\"", arg.to_string_lossy().replace('"', "\\\"")))
        .chain(["--elevated".into()])
        .collect::<Vec<_>>()
        .join(" ");
    let (verb, file, parameters) = (wide("runas"), wide(exe), wide(parameters));
    let mut info: SHELLEXECUTEINFOW = unsafe { zeroed() };
    info.cbSize = size_of::<SHELLEXECUTEINFOW>() as u32;
    info.fMask = SEE_MASK_NOCLOSEPROCESS;
    info.lpVerb = verb.as_ptr();
    info.lpFile = file.as_ptr();
    info.lpParameters = parameters.as_ptr();
    // The elevated copy is a console program with nothing to show.
    info.nShow = SW_HIDE;
    if unsafe { ShellExecuteExW(&mut info) } == 0 {
        return Err(io::Error::last_os_error().to_string());
    }
    if unsafe { WaitForSingleObject(info.hProcess, INFINITE) } == WAIT_FAILED {
        unsafe { CloseHandle(info.hProcess) };
        return Err(io::Error::last_os_error().to_string());
    }
    let mut code = 1;
    unsafe {
        GetExitCodeProcess(info.hProcess, &mut code);
        CloseHandle(info.hProcess)
    };
    if code == 0 {
        Ok(())
    } else {
        Err(format!("elevated route setup failed ({code})"))
    }
}

use std::os::windows::ffi::OsStringExt;
