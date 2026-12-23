//! What a plugin's options have saved, read and written beside them: what
//! an earlier version kept there under an option it no longer has.
//! `Options::load` reads the rest, so take over before it.

use protoncord_phoenix_api::{Host, Status};

/// Where `Options` saves, each value under its option's ID.
const OPTIONS: &str = "options";

/// The bytes saved under `id`, if any are.
pub fn read(host: Host, id: &str) -> Option<Vec<u8>> {
    host.storage().ok()?.begin_read(OPTIONS).ok()?.get(id).ok()?
}

/// The text saved under `id`, if there is one.
pub fn text(host: Host, id: &str) -> Option<String> {
    String::from_utf8(read(host, id)?).ok()
}

/// Whether the switch `id` was saved as on.
pub fn is_on(host: Host, id: &str) -> bool {
    read(host, id).is_some_and(|bytes| bytes == [1])
}

/// Saves `text` under `id`.
pub fn write(host: Host, id: &str, text: &str) -> Result<(), Status> {
    let mut write = host.storage()?.begin_write(OPTIONS)?;
    write.put(id, text)?;
    write.commit()
}
