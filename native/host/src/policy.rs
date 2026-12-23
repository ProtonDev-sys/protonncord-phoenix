//! Which conversations are protected: the host-held list the send gates
//! enforce, independent of any plugin.
//!
//! It is stored readably, without keys, so it applies from the first moment
//! Phoenix runs, before or without the plugin that encrypts. Until the list
//! is loaded, or if it cannot be read, every conversation counts as
//! protected: sends are refused rather than risk plaintext.

use std::{
    collections::HashSet,
    fs,
    io::Write,
    path::{Path, PathBuf},
    sync::{PoisonError, RwLock, TryLockError},
};

enum State {
    Loading,
    Ready(HashSet<(u64, u64)>),
    Unreadable(String),
}

struct Policy {
    state: State,
    path: Option<PathBuf>,
}

static POLICY: RwLock<Policy> = RwLock::new(Policy {
    state: State::Loading,
    path: None,
});

const HEADER: &str = "protoncord-protected 1";

/// Loads the list from `path`; a missing file is an empty list.
pub(crate) fn load(path: &Path) {
    let state = match fs::read_to_string(path) {
        Ok(text) => parse(&text).map_or_else(State::Unreadable, State::Ready),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => State::Ready(HashSet::new()),
        Err(error) => State::Unreadable(error.to_string()),
    };
    let mut policy = POLICY.write().unwrap_or_else(PoisonError::into_inner);
    *policy = Policy {
        state,
        path: Some(path.to_owned()),
    };
}

fn parse(text: &str) -> Result<HashSet<(u64, u64)>, String> {
    let mut lines = text.lines();
    if lines.next() != Some(HEADER) {
        return Err("the protected conversation list has an unknown format".into());
    }
    lines
        .filter(|line| !line.is_empty())
        .map(|line| {
            let mut fields = line.split(' ');
            match (fields.next(), fields.next(), fields.next()) {
                (Some(account), Some(channel), None) => account
                    .parse()
                    .ok()
                    .zip(channel.parse().ok())
                    .ok_or_else(|| format!("invalid protected conversation entry: {line}")),
                _ => Err(format!("invalid protected conversation entry: {line}")),
            }
        })
        .collect()
}

fn format(protected: &HashSet<(u64, u64)>) -> String {
    let mut entries: Vec<_> = protected.iter().collect();
    entries.sort_unstable();
    let mut text = format!("{HEADER}\n");
    for (account, channel) in entries {
        text.push_str(&format!("{account} {channel}\n"));
    }
    text
}

/// Whether `account`'s conversation `channel` is protected. True while the
/// list is not known.
pub(crate) fn is_protected(account: u64, channel: u64) -> bool {
    match &POLICY.read().unwrap_or_else(PoisonError::into_inner).state {
        State::Ready(protected) => protected.contains(&(account, channel)),
        State::Loading | State::Unreadable(_) => true,
    }
}

/// A nonblocking policy lookup for Phoenix's UI thread. `None` means an
/// update currently owns the write lock; optional UI actions should be
/// omitted rather than make menu construction wait for a disk flush.
pub(crate) fn try_is_protected(account: u64, channel: u64) -> Option<bool> {
    let policy = match POLICY.try_read() {
        Ok(policy) => policy,
        Err(TryLockError::WouldBlock) => return None,
        Err(TryLockError::Poisoned(error)) => error.into_inner(),
    };
    Some(match &policy.state {
        State::Ready(protected) => protected.contains(&(account, channel)),
        State::Loading | State::Unreadable(_) => true,
    })
}

/// Whether `channel` is protected for any account. True while the list is
/// not known. The transport gate does not always know which account a request
/// is for, so it protects a channel any signed-in account protects: one that
/// does not encrypt there is told so by the plugin, and nothing goes out.
pub(crate) fn channel_protected(channel: u64) -> bool {
    match &POLICY.read().unwrap_or_else(PoisonError::into_inner).state {
        State::Ready(protected) => protected.iter().any(|&(_, protected)| protected == channel),
        State::Loading | State::Unreadable(_) => true,
    }
}

/// `channel_protected` without waiting, for Phoenix's UI thread: `None`
/// while an update owns the write lock.
pub(crate) fn try_channel_protected(channel: u64) -> Option<bool> {
    let policy = match POLICY.try_read() {
        Ok(policy) => policy,
        Err(TryLockError::WouldBlock) => return None,
        Err(TryLockError::Poisoned(error)) => error.into_inner(),
    };
    Some(match &policy.state {
        State::Ready(protected) => protected.iter().any(|&(_, protected)| protected == channel),
        State::Loading | State::Unreadable(_) => true,
    })
}

/// Every conversation protected for some account, or `None` while the
/// list is not known.
pub(crate) fn protected_channels() -> Option<Vec<u64>> {
    match &POLICY.read().unwrap_or_else(PoisonError::into_inner).state {
        State::Ready(protected) => {
            let mut channels: Vec<u64> = protected.iter().map(|&(_, channel)| channel).collect();
            channels.sort_unstable();
            channels.dedup();
            Some(channels)
        }
        State::Loading | State::Unreadable(_) => None,
    }
}

/// Whether any conversation is protected. True while the list is not known.
pub(crate) fn any_protected() -> bool {
    match &POLICY.read().unwrap_or_else(PoisonError::into_inner).state {
        State::Ready(protected) => !protected.is_empty(),
        State::Loading | State::Unreadable(_) => true,
    }
}

/// Why the list is unavailable, if it is.
pub(crate) fn problem() -> Option<String> {
    match &POLICY.read().unwrap_or_else(PoisonError::into_inner).state {
        State::Ready(_) => None,
        State::Loading => Some("the protected conversation list has not loaded".into()),
        State::Unreadable(error) => Some(error.clone()),
    }
}

/// Protects or unprotects a conversation, saving the list before the change
/// takes effect, so a crash never loses a protection.
pub(crate) fn set(account: u64, channel: u64, protected: bool) -> Result<(), String> {
    let mut policy = POLICY.write().unwrap_or_else(PoisonError::into_inner);
    let path = policy
        .path
        .clone()
        .ok_or("the protected conversation list has no location")?;
    let State::Ready(current) = &policy.state else {
        return Err("the protected conversation list is unavailable".into());
    };
    if current.contains(&(account, channel)) == protected {
        return Ok(());
    }
    let mut next = current.clone();
    if protected {
        next.insert((account, channel));
    } else {
        next.remove(&(account, channel));
    }
    write_atomic(&path, &format(&next))?;
    policy.state = State::Ready(next);
    Ok(())
}

fn write_atomic(path: &Path, text: &str) -> Result<(), String> {
    if let Some(directory) = path.parent() {
        fs::create_dir_all(directory).map_err(|error| error.to_string())?;
    }
    let partial = path.with_extension(format!("{}.partial", std::process::id()));
    let result = (|| {
        let mut file = fs::File::create(&partial)?;
        file.write_all(text.as_bytes())?;
        file.sync_all()?;
        drop(file);
        fs::rename(&partial, path)
    })();
    result.map_err(|error| {
        let _ = fs::remove_file(&partial);
        format!("cannot save the protected conversation list: {error}")
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lists_round_trip_and_reject_damage() {
        let protected: HashSet<(u64, u64)> = [(1, 2), (1, 3), (4, 2)].into();
        assert_eq!(parse(&format(&protected)).unwrap(), protected);
        assert!(parse("").is_err());
        assert!(parse(&format!("{HEADER}\n1 x\n")).is_err());
        assert!(parse(&format!("{HEADER}\n1 2 3\n")).is_err());
        assert_eq!(parse(&format!("{HEADER}\n")).unwrap(), HashSet::new());
    }

    #[test]
    fn ui_lookup_never_waits_for_a_writer() {
        let _writer = POLICY.write().unwrap_or_else(PoisonError::into_inner);
        assert_eq!(try_is_protected(1, 2), None);
    }
}
