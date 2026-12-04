//! The host's own check of what it gives plugins: the key-value store and
//! Windows encryption, tried here without a plugin, and that the program
//! plugins run in is where it is started from.
//!
//! The Developer page runs it on request. Nothing a plugin owns is touched:
//! the store is one of the check's own, in `data\.developer`.

use super::{secrets, storage::PluginStorage};
use protoncord_phoenix_api::{BUFFER_TOO_SMALL, DENIED, NOT_FOUND, OK, PcHandle, Status, TX_READ, TX_WRITE};
use std::path::Path;

/// One thing tried: what it was, and what was found or what went wrong.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Check {
    pub(crate) name: &'static str,
    pub(crate) result: Result<String, String>,
}

/// The name encryption is tried under. No plugin can have it: a plugin's ID
/// does not start with a dot.
const OWNER: &str = ".developer";

fn status(what: &str, status: Status) -> Result<(), String> {
    if status == OK { Ok(()) } else { Err(format!("{what} failed (status {status})")) }
}

fn get(storage: &PluginStorage, tx: PcHandle, key: &[u8]) -> Result<Option<Vec<u8>>, String> {
    let mut required = 0usize;
    match storage.get(tx, key, std::ptr::null_mut(), 0, &raw mut required) {
        NOT_FOUND => return Ok(None),
        OK => return Ok(Some(Vec::new())),
        BUFFER_TOO_SMALL => {}
        other => return Err(format!("reading a key failed (status {other})")),
    }
    let mut value = vec![0u8; required];
    status("reading a key", storage.get(tx, key, value.as_mut_ptr(), value.len(), &raw mut required))?;
    value.truncate(required);
    Ok(Some(value))
}

/// A write that is committed is read back; one that is abandoned leaves
/// nothing. Returns how many times this has now been done here.
fn storage(root: &Path) -> Result<String, String> {
    let storage = PluginStorage::new(root.to_owned());
    let begin = |mode| storage.begin("check", mode).map_err(|status| format!("opening the store failed (status {status})"));

    let tx = begin(TX_WRITE)?;
    let runs = get(&storage, tx, b"runs")?
        .and_then(|bytes| bytes.try_into().ok())
        .map_or(0u64, u64::from_le_bytes)
        .saturating_add(1);
    status("writing a key", storage.put(tx, b"runs", &runs.to_le_bytes()))?;
    status("committing", storage.commit(tx))?;

    let tx = begin(TX_WRITE)?;
    status("writing a key", storage.put(tx, b"abandoned", b"never kept"))?;
    status("abandoning a write", storage.abort(tx))?;

    let tx = begin(TX_READ)?;
    let kept = get(&storage, tx, b"runs")?;
    let abandoned = get(&storage, tx, b"abandoned")?;
    status("closing the store", storage.abort(tx))?;
    if kept.as_deref() != Some(&runs.to_le_bytes()[..]) {
        return Err("a committed write was not read back".into());
    }
    if abandoned.is_some() {
        return Err("an abandoned write was kept".into());
    }
    Ok(format!("A committed write was read back and an abandoned one left nothing (run {runs})"))
}

fn sealed(purpose: &str, plain: &[u8]) -> Result<Vec<u8>, Status> {
    let mut required = 0usize;
    match secrets::protect(OWNER, purpose, plain, std::ptr::null_mut(), 0, &raw mut required) {
        BUFFER_TOO_SMALL => {}
        other => return Err(other),
    }
    let mut output = vec![0u8; required];
    match secrets::protect(OWNER, purpose, plain, output.as_mut_ptr(), output.len(), &raw mut required) {
        OK => {
            output.truncate(required);
            Ok(output)
        }
        other => Err(other),
    }
}

fn opened(purpose: &str, sealed: &[u8]) -> Result<Vec<u8>, Status> {
    // What comes out is never longer than what went in.
    let mut output = vec![0u8; sealed.len()];
    let mut required = 0usize;
    match secrets::unprotect(OWNER, purpose, sealed, output.as_mut_ptr(), output.len(), &raw mut required) {
        OK => {
            output.truncate(required);
            Ok(output)
        }
        other => Err(other),
    }
}

/// What is sealed for one purpose opens for it, and for no other.
fn encryption() -> Result<String, String> {
    let plain = b"protonncord developer check";
    let envelope = sealed("check", plain).map_err(|status| format!("sealing failed (status {status})"))?;
    if envelope.windows(plain.len()).any(|window| window == plain) {
        return Err("what was sealed can be read as it is".into());
    }
    match opened("check", &envelope) {
        Ok(bytes) if bytes == plain => {}
        Ok(_) => return Err("what was sealed did not open as it was".into()),
        Err(status) => return Err(format!("opening failed (status {status})")),
    }
    match opened("another", &envelope) {
        Err(DENIED) => Ok("Sealed for this Windows user, opened again, and refused for another purpose".into()),
        Ok(_) => Err("what was sealed for one purpose opened for another".into()),
        Err(status) => Err(format!("another purpose was not refused as it should be (status {status})")),
    }
}

/// The program each plugin runs in sits beside the host.
fn sandbox() -> Result<String, String> {
    let module = crate::module_path().ok_or("the host does not know where it is")?;
    let runner = protoncord_sandbox::outside::runner_beside(&module);
    if runner.is_file() {
        Ok(runner.display().to_string())
    } else {
        Err(format!("{} is missing", runner.display()))
    }
}

/// Tries each of them, with `home` as where ProtonnCord's files are.
pub(crate) fn run(home: &Path) -> Vec<Check> {
    let tried = |name, check: &dyn Fn() -> Result<String, String>| Check {
        name,
        result: std::panic::catch_unwind(std::panic::AssertUnwindSafe(check))
            .unwrap_or_else(|_| Err("the check itself failed".into())),
    };
    vec![
        tried("Plugin storage", &|| storage(&home.join("data").join(OWNER).join("storage"))),
        tried("Windows encryption", &encryption),
        tried("Plugin sandbox", &sandbox),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn storage_and_encryption_pass_and_count_their_runs() {
        let home = std::env::temp_dir().join(format!("protoncord-developer-check-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&home);
        let root = home.join("data").join(OWNER).join("storage");
        assert!(storage(&root).unwrap().ends_with("(run 1)"));
        assert!(storage(&root).unwrap().ends_with("(run 2)"));
        encryption().unwrap();
        // Every check is reported, whatever became of it.
        let names: Vec<_> = run(&home).into_iter().map(|check| check.name).collect();
        assert_eq!(names, ["Plugin storage", "Windows encryption", "Plugin sandbox"]);
        let _ = std::fs::remove_dir_all(&home);
    }
}
