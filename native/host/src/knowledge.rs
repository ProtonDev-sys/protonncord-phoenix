//! What earlier Discord builds showed about themselves, carried to the
//! next build.
//!
//! The search derives values such as field offsets from Phoenix's own code
//! where it can, and remembers each one. A later build may stop showing a
//! value (2.0.101321 dropped the Spotify account's serializer, the only
//! code naming its `premium` field). The search then tries the remembered
//! values, and the values from the builds this ProtonnCord was made
//! against, and uses one only where the new build's code has exactly one
//! place it fits.
//!
//! Only the search writes here, and it runs on the first start of a new
//! Discord or ProtonnCord build; a start that reads its sites from the
//! cache never touches this file.

use serde::{Deserialize, Serialize};
use std::{
    collections::BTreeMap,
    path::PathBuf,
    sync::{Mutex, PoisonError},
};

/// The most values kept for one name, newest first.
const MOST_VALUES: usize = 4;

#[derive(Default, Serialize, Deserialize)]
struct Store {
    values: BTreeMap<String, Vec<u64>>,
    #[serde(skip)]
    changed: bool,
}

static STORE: Mutex<Option<Store>> = Mutex::new(None);

fn path() -> Option<PathBuf> {
    Some(crate::local_directory().ok()?.join("cache").join("knowledge.json"))
}

fn with<T>(use_store: impl FnOnce(&mut Store) -> T) -> T {
    let mut store = STORE.lock().unwrap_or_else(PoisonError::into_inner);
    let store = store.get_or_insert_with(|| {
        // Tests search builds on disk; what this machine's Discord showed
        // must not change their answers.
        if cfg!(test) {
            return Store::default();
        }
        path()
            .and_then(|path| crate::compatibility::read(&path, 64 * 1024).ok())
            .and_then(|bytes| serde_json::from_slice::<Store>(&bytes).ok())
            .map(|mut store| {
                for values in store.values.values_mut() {
                    values.truncate(MOST_VALUES);
                }
                store
            })
            .unwrap_or_default()
    });
    use_store(store)
}

/// Notes that this build showed `value` for `name`.
pub(crate) fn remember(name: &str, value: u64) {
    with(|store| {
        let values = store.values.entry(name.to_owned()).or_default();
        if values.first() != Some(&value) {
            values.retain(|&known| known != value);
            values.insert(0, value);
            values.truncate(MOST_VALUES);
            store.changed = true;
        }
    });
}

/// The values earlier builds showed for `name`, newest first, then those
/// in `seed` (from the builds this ProtonnCord was made against).
pub(crate) fn recall(name: &str, seed: &[u64]) -> Vec<u64> {
    let mut values = with(|store| store.values.get(name).cloned().unwrap_or_default());
    for &value in seed {
        if !values.contains(&value) {
            values.push(value);
        }
    }
    values
}

/// The one of `candidates` whose value is a remembered one for `name`
/// (see [`recall`]), by the first remembered value that matches exactly
/// one candidate.
pub(crate) fn pick<T: Copy>(name: &str, seed: &[u64], candidates: &[(T, u64)]) -> Option<T> {
    recall(name, seed).into_iter().find_map(|value| {
        match candidates.iter().filter(|(_, candidate)| *candidate == value).collect::<Vec<_>>()[..] {
            [(found, _)] => Some(*found),
            _ => None,
        }
    })
}

/// Writes what the search learned, if anything changed.
pub(crate) fn save() {
    let Some(path) = path() else { return };
    let bytes = with(|store| {
        if !store.changed {
            return None;
        }
        store.changed = false;
        serde_json::to_vec_pretty(store).ok()
    });
    let Some(bytes) = bytes else { return };
    let _ = crate::compatibility::write(&path, &bytes);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn picks_the_candidate_a_remembered_value_fits_once() {
        remember("knowledge-test", 0x182);
        remember("knowledge-test", 0x183);
        assert_eq!(recall("knowledge-test", &[0x182, 0x10]), [0x183, 0x182, 0x10]);
        // 0x183 fits nothing; 0x182 fits one.
        assert_eq!(pick("knowledge-test", &[], &[('a', 0x180), ('b', 0x182), ('c', 0x181)]), Some('b'));
        // A value that fits two candidates picks neither.
        assert_eq!(pick("knowledge-test", &[], &[('a', 0x182), ('b', 0x182)]), None);
        assert_eq!(pick("knowledge-test-unknown", &[7], &[('a', 7)]), Some('a'));
    }
}
