//! ProtonnCord in Windows' list of installed apps, for this user, with the
//! setup program kept beside the runtime to uninstall it.

use crate::install::{Places, SETUP};
use std::{
    ffi::OsStr,
    fs, io,
    os::windows::ffi::OsStrExt,
    path::Path,
    ptr::{null, null_mut},
};
use windows_sys::Win32::{
    Foundation::{ERROR_FILE_NOT_FOUND, ERROR_SUCCESS},
    System::Registry::{
        HKEY, HKEY_CURRENT_USER, KEY_SET_VALUE, REG_DWORD, REG_OPTION_NON_VOLATILE, REG_SZ, RegCloseKey,
        RegCreateKeyExW, RegDeleteTreeW, RegSetValueExW,
    },
};

/// Where Windows keeps what a user has installed.
const LIST: &str = r"Software\Microsoft\Windows\CurrentVersion\Uninstall";
/// ProtonnCord's entry in it.
pub const ENTRY: &str = "ProtonnCord";

fn wide(text: impl AsRef<OsStr>) -> Vec<u16> {
    text.as_ref().encode_wide().chain([0]).collect()
}

fn done(result: u32) -> io::Result<()> {
    if result == ERROR_SUCCESS { Ok(()) } else { Err(io::Error::from_raw_os_error(result as i32)) }
}

struct Key(HKEY);

impl Key {
    fn text(&self, name: &str, value: impl AsRef<OsStr>) -> io::Result<()> {
        let value = wide(value);
        // SAFETY: the key is open and the value is the stated bytes long.
        done(unsafe {
            RegSetValueExW(self.0, wide(name).as_ptr(), 0, REG_SZ, value.as_ptr().cast(), (value.len() * 2) as u32)
        })
    }

    fn number(&self, name: &str, value: u32) -> io::Result<()> {
        // SAFETY: the key is open and the value is four bytes.
        done(unsafe { RegSetValueExW(self.0, wide(name).as_ptr(), 0, REG_DWORD, (&raw const value).cast(), 4) })
    }
}

impl Drop for Key {
    fn drop(&mut self) {
        // SAFETY: the key is open and closed once.
        unsafe { RegCloseKey(self.0) };
    }
}

/// Lists this install under `entry`, with `setup` (the setup program that
/// is running) kept in `places.local` as what uninstalls it.
pub fn add(entry: &str, places: &Places, version: &str, setup: &Path) -> Result<(), String> {
    let kept = places.local.join(SETUP);
    let same = |left: &Path, right: &Path| left.canonicalize().ok().zip(right.canonicalize().ok()).is_some_and(|(l, r)| l == r);
    if !same(setup, &kept) {
        fs::create_dir_all(&places.local).map_err(|error| error.to_string())?;
        // Never truncate the working uninstaller on a failed copy.
        let stage = kept.with_extension(format!("{}.partial", std::process::id()));
        let mut output = fs::File::create_new(&stage).map_err(|error| error.to_string())?;
        let result = (|| {
            io::copy(&mut fs::File::open(setup)?, &mut output)?;
            output.sync_all()?;
            drop(output);
            fs::rename(&stage, &kept)
        })();
        if let Err(error) = result {
            let _ = fs::remove_file(stage);
            return Err(format!("cannot keep the setup program: {error}"));
        }
    }
    let mut key = null_mut();
    // SAFETY: the path is NUL-terminated and the key written on success.
    done(unsafe {
        RegCreateKeyExW(
            HKEY_CURRENT_USER,
            wide(format!(r"{LIST}\{entry}")).as_ptr(),
            0,
            null(),
            REG_OPTION_NON_VOLATILE,
            KEY_SET_VALUE,
            null(),
            &mut key,
            null_mut(),
        )
    })
    .map_err(|error| error.to_string())?;
    let key = Key(key);
    let size = fs::metadata(&kept).map(|file| file.len() / 1024).unwrap_or(0);
    (|| {
        key.text("DisplayName", "ProtonnCord for Discord Phoenix")?;
        key.text("DisplayVersion", version)?;
        key.text("Publisher", "ProtonnCord")?;
        key.text("InstallLocation", &places.local)?;
        key.text("DisplayIcon", &kept)?;
        key.text("UninstallString", format!("\"{}\" --uninstall", kept.display()))?;
        key.text("QuietUninstallString", format!("\"{}\" --uninstall --quiet", kept.display()))?;
        key.number("EstimatedSize", u32::try_from(size).unwrap_or(u32::MAX))?;
        key.number("NoModify", 1)?;
        key.number("NoRepair", 1)
    })()
    .map_err(|error: io::Error| format!("cannot list ProtonnCord as installed: {error}"))
}

/// Takes the entry out of the list. The kept setup program is the caller's
/// to remove: it may be the program that is running.
pub fn remove(entry: &str) -> io::Result<()> {
    let mut list = null_mut();
    // SAFETY: the path is NUL-terminated and the key written on success.
    done(unsafe { RegCreateKeyExW(HKEY_CURRENT_USER, wide(LIST).as_ptr(), 0, null(), REG_OPTION_NON_VOLATILE, KEY_SET_VALUE, null(), &mut list, null_mut()) })?;
    let list = Key(list);
    // SAFETY: the list is open and the name NUL-terminated.
    match unsafe { RegDeleteTreeW(list.0, wide(entry).as_ptr()) } {
        ERROR_FILE_NOT_FOUND => Ok(()),
        result => done(result),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::process::Command;

    #[test]
    fn an_install_is_listed_with_what_uninstalls_it() {
        let entry = format!("ProtonnCordTest{}", std::process::id());
        let root = std::env::temp_dir().join(format!("protoncord-registered-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let places = Places { home: root.join("home"), local: root.join("local"), phoenix: root.join("Discord.exe") };
        let setup = root.join("downloaded.exe");
        fs::create_dir_all(&root).unwrap();
        fs::write(&setup, b"the setup program").unwrap();
        add(&entry, &places, "1.2.3", &setup).unwrap();
        assert_eq!(fs::read(places.local.join(SETUP)).unwrap(), b"the setup program");
        let query = |entry: &str| {
            let output = Command::new("reg").args(["query", &format!(r"HKCU\{LIST}\{entry}")]).output().unwrap();
            (output.status.success(), String::from_utf8_lossy(&output.stdout).into_owned())
        };
        let (found, values) = query(&entry);
        assert!(found && values.contains("1.2.3") && values.contains("--uninstall"), "{values}");
        assert!(values.contains(&places.local.join(SETUP).display().to_string()), "{values}");
        assert!(add(&entry, &places, "1.2.4", &root.join("missing.exe")).is_err());
        assert_eq!(fs::read(places.local.join(SETUP)).unwrap(), b"the setup program");
        // Run again from where it is kept, it is not copied over itself.
        add(&entry, &places, "1.2.4", &places.local.join(SETUP)).unwrap();
        assert!(query(&entry).1.contains("1.2.4"));
        remove(&entry).unwrap();
        assert!(!query(&entry).0);
        remove(&entry).unwrap();
        fs::remove_dir_all(root).unwrap();
    }
}
