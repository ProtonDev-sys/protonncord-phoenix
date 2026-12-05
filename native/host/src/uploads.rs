//! Plugins' upload hooks (`protoncord.uploads`): each file of a message the
//! user sends, outside protected conversations, is given to the hooks before
//! it is uploaded, and they may rename it or replace its contents.
//!
//! While any hook is set, `crate::drafts` holds new drafts on the loopback
//! server instead of letting Phoenix upload them, and the body gate
//! (`crate::send`) runs the hooks and uploads what they leave when the
//! message is sent.

use crate::log;
use protoncord_phoenix_api::{MAX_UPLOAD_FILE, is_upload_name};
use std::sync::{
    Mutex, PoisonError, RwLock,
    atomic::{AtomicBool, Ordering},
};

/// A file of a message being sent, as a hook is given it.
pub(crate) struct Upload<'a> {
    pub(crate) name: &'a str,
    pub(crate) mime: &'a str,
    pub(crate) bytes: &'a [u8],
    pub(crate) spoiler: bool,
}

/// What a hook answered: a new name, new contents, or both.
#[derive(Default)]
pub(crate) struct Changed {
    pub(crate) name: Option<String>,
    pub(crate) bytes: Option<Vec<u8>>,
}

/// A plugin's hook: account, channel, the file. `None` leaves it.
pub(crate) type Hook = Box<dyn Fn(u64, u64, &Upload) -> Option<Changed> + Send + Sync>;

static HOOKS: RwLock<Vec<(u64, Hook)>> = RwLock::new(Vec::new());
static ANY: AtomicBool = AtomicBool::new(false);
/// The plugin generations whose changes have been logged once.
static LOGGED: Mutex<Vec<u64>> = Mutex::new(Vec::new());

/// Sets, or with `None` removes, one plugin generation's hook. Hooks run in
/// the order they were first set.
pub(crate) fn set_hook(owner: u64, hook: Option<Hook>) {
    let mut hooks = HOOKS.write().unwrap_or_else(PoisonError::into_inner);
    match (hooks.iter().position(|(id, _)| *id == owner), hook) {
        (Some(at), Some(hook)) => hooks[at].1 = hook,
        (None, Some(hook)) => hooks.push((owner, hook)),
        (Some(at), None) => drop(hooks.remove(at)),
        (None, None) => {}
    }
    ANY.store(!hooks.is_empty(), Ordering::Release);
}

pub(crate) fn revoke(owner: u64) {
    set_hook(owner, None);
}

/// Whether any plugin has an upload hook.
pub(crate) fn any() -> bool {
    ANY.load(Ordering::Acquire)
}

/// A file after the hooks: its name and contents, and whether the contents
/// changed.
pub(crate) struct Hooked {
    pub(crate) name: String,
    pub(crate) bytes: Vec<u8>,
    pub(crate) contents_changed: bool,
}

/// Runs every hook on one file, each given what the one before left. An
/// answer with a name that cannot name a file, or contents that are empty
/// or too large, is not taken.
pub(crate) fn run(account: u64, channel: u64, file: &Upload) -> Hooked {
    let mut name = file.name.to_owned();
    let mut bytes: Option<Vec<u8>> = None;
    let hooks = HOOKS.read().unwrap_or_else(PoisonError::into_inner);
    for (owner, hook) in hooks.iter() {
        // New contents have no known type.
        let current = Upload {
            name: &name,
            mime: if bytes.is_some() { "" } else { file.mime },
            bytes: bytes.as_deref().unwrap_or(file.bytes),
            spoiler: file.spoiler,
        };
        let Some(changed) = hook(account, channel, &current) else { continue };
        if let Err(why) = taken(&changed) {
            log("uploads", "WARN", &format!("a plugin's answer for a file being sent was not taken: {why}"));
            continue;
        }
        let mut done = Vec::new();
        let renamed = changed.name.filter(|new| *new != name);
        if renamed.is_some() {
            done.push("renamed it".to_owned());
        }
        if let Some(new) = &changed.bytes {
            done.push(format!("replaced its {} bytes with {}", current.bytes.len(), new.len()));
        }
        if let Some(new) = renamed {
            name = new;
        }
        if let Some(new) = changed.bytes {
            bytes = Some(new);
        }
        if !done.is_empty() {
            let mut logged = LOGGED.lock().unwrap_or_else(PoisonError::into_inner);
            if !logged.contains(owner) {
                logged.push(*owner);
                log(
                    "uploads",
                    "INFO",
                    &format!("a plugin changed a file being sent: {}; later changes are not logged", done.join(" and ")),
                );
            }
        }
    }
    let contents_changed = bytes.is_some();
    Hooked { name, bytes: bytes.unwrap_or_else(|| file.bytes.to_vec()), contents_changed }
}

/// Whether a hook's answer can be taken.
fn taken(changed: &Changed) -> Result<(), &'static str> {
    if changed.name.as_deref().is_some_and(|name| !is_upload_name(name)) {
        return Err("the name cannot name a file");
    }
    if changed.bytes.as_ref().is_some_and(|bytes| bytes.is_empty() || bytes.len() > MAX_UPLOAD_FILE) {
        return Err("the contents are empty or too large");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hooks_run_in_order_and_bad_answers_are_left() {
        // Owners far from any real generation's.
        set_hook(
            9101,
            Some(Box::new(|_, _, file| Some(Changed { name: Some(format!("first-{}", file.name)), bytes: None }))),
        );
        set_hook(
            9102,
            Some(Box::new(|_, _, file| {
                let mut bytes = file.bytes.to_vec();
                bytes.extend_from_slice(file.name.as_bytes());
                Some(Changed { name: None, bytes: Some(bytes) })
            })),
        );
        set_hook(9103, Some(Box::new(|_, _, _| Some(Changed { name: Some("a/b".into()), bytes: None }))));
        set_hook(9104, Some(Box::new(|_, _, _| Some(Changed { name: None, bytes: Some(Vec::new()) }))));
        assert!(any());
        let file = Upload { name: "x.txt", mime: "text/plain", bytes: b"hi ", spoiler: false };
        let hooked = run(1, 2, &file);
        assert_eq!(hooked.name, "first-x.txt");
        assert_eq!(hooked.bytes, b"hi first-x.txt");
        assert!(hooked.contents_changed);
        for owner in [9101, 9102, 9103, 9104] {
            revoke(owner);
        }
        let hooked = run(1, 2, &file);
        assert_eq!((hooked.name.as_str(), hooked.bytes.as_slice(), hooked.contents_changed), ("x.txt", &b"hi "[..], false));
    }
}
