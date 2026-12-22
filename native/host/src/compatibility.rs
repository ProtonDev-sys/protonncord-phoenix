//! Small, disposable records shared by Phoenix launches. Stable, PTB,
//! Canary and a rollback can all be in use on one machine. Never reuse a
//! compatibility decision merely because the last launch made it.

use protoncord_hook::Image;
use sha2::{Digest, Sha256};
use std::{
    fs::{self, File},
    io::{self, Read, Write},
    path::{Path, PathBuf},
    sync::atomic::{AtomicU64, Ordering},
};

/// A Rust panic in one read-only compatibility check must disable only
/// that feature. Installation has its own rollback boundary. Never use this
/// to continue after a partial write or a native fault.
pub(crate) fn check<T>(work: impl FnOnce() -> Result<T, String> + std::panic::UnwindSafe) -> Result<T, String> {
    std::panic::catch_unwind(work).unwrap_or_else(|_| Err("Compatibility check panicked on this Discord build".into()))
}

/// Run the same checks on low-resource starts and under the loader lock.
/// A failed thread creation has not run the task, so we can do it inline.
pub(crate) fn task<'scope, T: Send + 'scope>(
    scope: &'scope std::thread::Scope<'scope, '_>,
    work: impl FnOnce() -> T + Send + Copy + 'scope,
) -> impl FnOnce() -> T + 'scope {
    let worker = if protoncord_hook::image::parallel_enabled() {
        std::thread::Builder::new().spawn_scoped(scope, work).ok()
    } else {
        None
    };
    move || match worker {
        Some(worker) => worker.join().unwrap_or_else(|panic| std::panic::resume_unwind(panic)),
        None => work(),
    }
}

pub(crate) struct Build {
    pub(crate) id: String,
    pub(crate) label: String,
    /// A missing file identity must never count as an exact cache hit.
    pub(crate) cacheable: bool,
}

impl Build {
    /// The build `image` is, read from the file `phoenix`.
    pub(crate) fn of(image: &Image, phoenix: Option<&Path>) -> Self {
        Self::identify(image.build(), phoenix, crate::module_path().as_deref())
    }

    fn identify(header: (u32, u32, u32), phoenix: Option<&Path>, host: Option<&Path>) -> Self {
        let mut digest = Sha256::new();
        digest.update(format!("{}:{header:?}", env!("CARGO_PKG_VERSION")));
        let mut cacheable = true;
        for path in [phoenix, host] {
            // Include the actual channel and version directory. Do not store
            // local paths, or hash two entire binaries on every startup.
            // Windows names one file in either case, and a build looked at
            // ahead is not always named as Discord's launcher names it.
            digest.update([0]);
            if let Some(path) = path {
                let path = path.as_os_str().to_ascii_lowercase();
                let path = path.as_encoded_bytes();
                digest.update(path.strip_prefix(br"\\?\").unwrap_or(path));
            }
            let identity = path
                .and_then(|p| fs::metadata(p).ok())
                .filter(|m| m.is_file())
                .and_then(|m| {
                    let time = m.modified().ok()?.duration_since(std::time::UNIX_EPOCH).ok()?;
                    Some((m.len(), time.as_nanos()))
                });
            if identity.is_none() {
                cacheable = false;
            }
            digest.update(format!(":{identity:?}"));
        }
        let version = phoenix.and_then(protoncord_hook::location::integrated_version);
        let channel = phoenix
            .and_then(Path::parent)
            .and_then(Path::parent)
            .and_then(Path::file_name)
            .and_then(|s| s.to_str())
            .unwrap_or("");
        let product = if channel.eq_ignore_ascii_case("DiscordPTB") {
            "Discord PTB"
        } else if channel.eq_ignore_ascii_case("DiscordCanary") {
            "Discord Canary"
        } else {
            "Discord"
        };
        let label = match version {
            Some(version) => format!("{product} {version}"),
            None => format!("Phoenix build {:08x}", header.0),
        };
        Self {
            id: hex(&digest.finalize()),
            label,
            cacheable,
        }
    }
}

fn hex(bytes: &[u8]) -> String {
    use std::fmt::Write as _;
    let mut text = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        let _ = write!(text, "{byte:02x}");
    }
    text
}

/// An integrity check for accidental damage, in addition to validating the
/// build and every feature's requirements against the running image.
pub(crate) fn checked(text: &str) -> String {
    format!("sha256 {}\n{text}", hex(&Sha256::digest(text.as_bytes())))
}

pub(crate) fn verified(text: &str) -> Option<&str> {
    let (header, payload) = text.split_once('\n')?;
    (header.strip_prefix("sha256 ")? == hex(&Sha256::digest(payload.as_bytes()))).then_some(payload)
}

#[derive(Clone, Copy)]
pub(crate) enum Record {
    Sites,
    Icon,
    Guard,
}

const RETAIN: usize = 8;

impl Record {
    fn parts(self) -> (&'static str, &'static str, &'static str) {
        match self {
            Self::Sites => ("cache", "phoenix-sites-", ".txt"),
            Self::Icon => ("cache", "phoenix-icon-", ".txt"),
            Self::Guard => ("state", "crash-guard-", ".json"),
        }
    }

    pub(crate) fn path(self, local: &Path, id: &str) -> PathBuf {
        let (directory, prefix, suffix) = self.parts();
        local.join(directory).join(format!("{prefix}{id}{suffix}"))
    }

    /// Only delete our own, exactly named files, on the worker thread.
    pub(crate) fn prune(self, local: &Path, current: &str) {
        let (directory, prefix, suffix) = self.parts();
        let Ok(entries) = fs::read_dir(local.join(directory)) else {
            return;
        };
        let mut old: Vec<_> = entries
            .flatten()
            .filter_map(|entry| {
                let name = entry.file_name().into_string().ok()?;
                let id = name.strip_prefix(prefix)?.strip_suffix(suffix)?;
                if id == current || id.len() != 64 || !id.bytes().all(|b| b.is_ascii_hexdigit()) {
                    return None;
                }
                let meta = entry.metadata().ok()?;
                meta.is_file().then_some((meta.modified().ok()?, entry.path()))
            })
            .collect();
        old.sort_unstable();
        let excess = old.len().saturating_sub(RETAIN - 1);
        for (_, path) in old.into_iter().take(excess) {
            let _ = fs::remove_file(path);
        }
    }
}

pub(crate) fn read(path: &Path, limit: usize) -> io::Result<Vec<u8>> {
    let mut bytes = Vec::new();
    File::open(path)?.take(limit as u64 + 1).read_to_end(&mut bytes)?;
    if bytes.len() > limit {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "oversized compatibility record",
        ));
    }
    Ok(bytes)
}

/// A writer interrupted halfway leaves the previous record usable. A
/// concurrent process has a different temporary file, even on first launch.
pub(crate) fn write(path: &Path, bytes: &[u8]) -> io::Result<()> {
    static SERIAL: AtomicU64 = AtomicU64::new(0);
    if let Some(directory) = path.parent() {
        fs::create_dir_all(directory)?;
    }
    // Windows recycles PIDs. A stale partial from a crashed process must
    // not prevent the replacement from being written on the next launch.
    let mut retries = 3;
    let (mut file, temporary) = loop {
        let serial = SERIAL.fetch_add(1, Ordering::Relaxed);
        let temporary = path.with_extension(format!("{}-{serial}.partial", std::process::id()));
        match File::create_new(&temporary) {
            Ok(file) => break (file, temporary),
            Err(error) if retries > 0 && error.kind() == io::ErrorKind::AlreadyExists => retries -= 1,
            Err(error) => return Err(error),
        }
    };
    let result = file.write_all(bytes);
    drop(file);
    result.and_then(|()| fs::rename(&temporary, path)).inspect_err(|_| {
        let _ = fs::remove_file(&temporary);
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn failed_check_does_not_discard_sibling_results() {
        let results = std::thread::scope(|scope| {
            let first = task(scope, || check(|| Ok(41)));
            let failed = task(scope, || check::<usize>(|| panic!("unexpected layout")));
            let last = task(scope, || check(|| Ok(43)));
            [first(), failed(), last()]
        });
        assert_eq!(results[0], Ok(41));
        assert!(results[1].as_ref().unwrap_err().contains("panicked"));
        assert_eq!(results[2], Ok(43));
    }

    #[test]
    fn identity_is_for_the_running_channel_and_both_binaries() {
        let root = std::env::temp_dir().join(format!("pc-build-id-{}", std::process::id()));
        let stable = root.join(r"Discord\phoenix-2.0.10\Discord.exe");
        let ptb = root.join("DiscordPTB/phoenix-2.0.10/Discord.exe");
        let newer = root.join("Discord/phoenix-2.0.11/Discord.exe");
        let host = root.join("host.dll");
        for path in [&stable, &ptb, &newer, &host] {
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, b"sample").unwrap();
        }
        let build = |path: &Path| Build::identify((42, 0, 10), Some(path), Some(&host));
        let first = build(&stable);
        assert!(first.cacheable);
        assert_eq!(first.label, "Discord 2.0.10");
        assert_eq!(first.id, build(&stable).id);
        let named_otherwise = root.join(r"discord\Phoenix-2.0.10\DISCORD.exe");
        assert_eq!(first.id, build(&named_otherwise).id);
        assert_eq!(first.id, build(&PathBuf::from(format!(r"\\?\{}", stable.display()))).id);
        assert_ne!(first.id, build(&ptb).id);
        assert_eq!(build(&ptb).label, "Discord PTB 2.0.10");
        assert_ne!(first.id, build(&newer).id);
        assert_ne!(first.id, Build::identify((43, 0, 10), Some(&stable), Some(&host)).id);
        fs::write(&host, b"replacement").unwrap();
        assert_ne!(first.id, build(&stable).id);
        fs::remove_file(&host).unwrap();
        assert!(!build(&stable).cacheable);
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn retention_and_bounds_do_not_touch_unrelated_or_current_files() {
        let root = std::env::temp_dir().join(format!("pc-retain-{}", std::process::id()));
        let id = |n: usize| format!("{n:064x}");
        let current = Record::Sites.path(&root, &id(0));
        let other = Record::Icon.path(&root, &id(2));
        let unrelated = Record::Sites.path(&root, "notes");
        for path in [&other, &unrelated] {
            write(path, b"untouched").unwrap();
        }
        for i in 0..RETAIN + 5 {
            write(&Record::Sites.path(&root, &id(i)), b"first").unwrap();
        }
        Record::Sites.prune(&root, &id(0));
        assert_eq!(fs::read_dir(root.join("cache")).unwrap().count(), RETAIN + 2);
        assert_eq!(read(&current, 5).unwrap(), b"first");
        assert!(read(&current, 4).is_err());
        write(&current, b"second").unwrap();
        assert_eq!(read(&current, 6).unwrap(), b"second");
        assert!(other.exists() && unrelated.exists());
        fs::remove_dir_all(root).unwrap();
    }
}
