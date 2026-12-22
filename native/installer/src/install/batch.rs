//! Files that are replaced together: each is written beside its place, then
//! all are put there in order, and if one cannot be, what the others
//! replaced is put back. Files that are the same already are left alone.

use std::{
    borrow::Cow,
    fs,
    io::{self, Read, Write},
    path::{Path, PathBuf},
    sync::{
        Mutex, PoisonError,
        atomic::{AtomicU64, AtomicUsize, Ordering},
    },
    thread,
};

/// How many files are written at a time. Writing one is mostly waiting for
/// the disk to have it, and an update writes some three hundred.
const AT_ONCE: usize = 32;

fn sidecar(path: &Path, suffix: &str) -> PathBuf {
    static NEXT: AtomicU64 = AtomicU64::new(0);
    let serial = NEXT.fetch_add(1, Ordering::Relaxed);
    let name = path.file_name().expect("installation file").to_string_lossy();
    path.with_file_name(format!(".{name}.{}.{serial}.{suffix}", std::process::id()))
}

fn same(path: &Path, bytes: &[u8]) -> io::Result<bool> {
    let mut input = match fs::File::open(path) {
        Ok(file) => file,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(false),
        Err(error) => return Err(error),
    };
    if input.metadata()?.len() != bytes.len() as u64 {
        return Ok(false);
    }
    let mut block = [0u8; 32768];
    for chunk in bytes.chunks(block.len()) {
        input.read_exact(&mut block[..chunk.len()])?;
        if &block[..chunk.len()] != chunk {
            return Ok(false);
        }
    }
    Ok(true)
}

struct Change {
    target: PathBuf,
    staged: PathBuf,
    previous: Option<PathBuf>,
    program: bool,
    applied: bool,
}

impl Change {
    fn stage(target: &Path, bytes: &[u8], program: bool) -> io::Result<Self> {
        let staged = sidecar(target, "partial");
        let mut file = fs::File::create_new(&staged)?;
        let mut change = Self {
            target: target.into(),
            staged,
            previous: None,
            program,
            applied: false,
        };
        let written = file.write_all(bytes).and_then(|_| file.sync_all());
        drop(file);
        written?;
        if target.try_exists()? {
            let backup = sidecar(target, "backup");
            // An executable mapping can keep a hard link undeletable
            // until the old process exits. Give programs independent backups.
            if program || fs::hard_link(target, &backup).is_err() {
                let mut copy = fs::File::create_new(&backup)?;
                change.previous = Some(backup.clone());
                io::copy(&mut fs::File::open(target)?, &mut copy)?;
                copy.sync_all()?;
            }
            change.previous = Some(backup);
        }
        Ok(change)
    }

    fn apply(&mut self) -> io::Result<()> {
        if self.program {
            cleanup_programs(&self.target);
        }
        match fs::rename(&self.staged, &self.target) {
            Ok(()) => self.applied = true,
            Err(_) if self.program && self.previous.is_some() => {
                // Windows can rename a running launcher but cannot replace
                // it directly. The new file is already complete and synced.
                let aside = sidecar(&self.target, "old");
                fs::rename(&self.target, &aside)?;
                self.applied = true;
                fs::rename(&self.staged, &self.target)?;
                let _ = fs::remove_file(aside);
            }
            Err(error) => return Err(error),
        }
        Ok(())
    }

    fn undo(&mut self) -> io::Result<()> {
        if !self.applied {
            return Ok(());
        }
        self.applied = false;
        if let Some(previous) = self.previous.take() {
            // On failure leave the backup in place for recovery.
            fs::rename(previous, &self.target)
        } else {
            fs::remove_file(&self.target)
        }
    }
}

impl Drop for Change {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.staged);
        if let Some(previous) = &self.previous {
            let _ = fs::remove_file(previous);
        }
    }
}

fn cleanup_programs(target: &Path) {
    let Some(name) = target.file_name().and_then(|name| name.to_str()) else {
        return;
    };
    let prefix = format!(".{name}.");
    let Ok(entries) = fs::read_dir(target.parent().unwrap()) else {
        return;
    };
    for file in entries.flatten() {
        let file_name = file.file_name();
        let name = file_name.to_string_lossy();
        if name
            .strip_prefix(&prefix)
            .and_then(|rest| rest.strip_suffix(".old"))
            .and_then(|ids| ids.split_once('.'))
            .is_some_and(|(pid, serial)| pid.parse::<u32>().is_ok() && serial.parse::<u64>().is_ok())
        {
            let _ = fs::remove_file(file.path());
        }
    }
}

/// A file as it is to be.
struct Wanted<'a> {
    path: PathBuf,
    bytes: Cow<'a, [u8]>,
    program: bool,
}

#[derive(Default)]
pub(super) struct Batch<'a> {
    wanted: Vec<Wanted<'a>>,
    changes: Vec<Change>,
    created: Vec<PathBuf>,
}

impl<'a> Batch<'a> {
    /// Has `bytes` at `path`; `program` is one that may be running.
    pub fn add(&mut self, path: &Path, bytes: impl Into<Cow<'a, [u8]>>, program: bool) {
        self.wanted.push(Wanted { path: path.to_owned(), bytes: bytes.into(), program });
    }

    /// Writes what is not there yet beside its place. Nothing is replaced.
    pub fn stage(&mut self) -> Result<(), String> {
        let wanted = std::mem::take(&mut self.wanted);
        for file in &wanted {
            let folder = file.path.parent().expect("a file in a folder");
            if !folder.is_dir() {
                fs::create_dir_all(folder).map_err(|error| format!("cannot create {}: {error}", folder.display()))?;
                self.created.push(folder.to_owned());
            }
        }
        let (next, staged) = (AtomicUsize::new(0), Mutex::new(Vec::with_capacity(wanted.len())));
        thread::scope(|scope| {
            for _ in 0..AT_ONCE.min(wanted.len()) {
                scope.spawn(|| {
                    while let Some((at, file)) = Some(next.fetch_add(1, Ordering::Relaxed)).and_then(|at| Some((at, wanted.get(at)?))) {
                        let change = same(&file.path, &file.bytes)
                            .and_then(|same| (!same).then(|| Change::stage(&file.path, &file.bytes, file.program)).transpose())
                            .map_err(|error| format!("cannot prepare {}: {error}", file.path.display()));
                        staged.lock().unwrap_or_else(PoisonError::into_inner).push((at, change));
                    }
                });
            }
        });
        let mut staged = staged.into_inner().unwrap_or_else(PoisonError::into_inner);
        staged.sort_by_key(|(at, _)| *at);
        for (_, change) in staged {
            self.changes.extend(change?);
        }
        Ok(())
    }

    /// Puts every file in its place, in the order they were added, then
    /// does `finish`. Whichever fails, everything is as it was.
    pub fn commit(mut self, finish: impl FnOnce() -> Result<(), String>) -> Result<(), String> {
        self.stage()?;
        let result = self
            .changes
            .iter_mut()
            .try_for_each(|change| {
                change
                    .apply()
                    .map_err(|error| format!("cannot replace {}: {error}", change.target.display()))
            })
            .and_then(|_| finish());
        if let Err(mut message) = result {
            for change in self.changes.iter_mut().rev() {
                if let Err(error) = change.undo() {
                    message.push_str(&format!("; could not restore {}: {error}", change.target.display()));
                }
            }
            return Err(message);
        }
        for change in &mut self.changes {
            change.applied = false;
        }
        self.created.clear();
        Ok(())
    }
}

impl Drop for Batch<'_> {
    fn drop(&mut self) {
        // A panic during commit must not discard unrecovered backups.
        for change in self.changes.iter_mut().rev() {
            let _ = change.undo();
        }
        self.changes.clear();
        for path in self.created.iter().rev() {
            // Only empty directories created by this attempt.
            let _ = fs::remove_dir(path);
        }
    }
}
