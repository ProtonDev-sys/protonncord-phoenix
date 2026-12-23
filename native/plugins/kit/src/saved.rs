//! Options that took the place of others: what an earlier version of a
//! plugin saved under other names is taken over once, so an update keeps
//! what the user set.

use protoncord_phoenix_api::{Host, Status};

/// Where `Options` keeps a plugin's values.
const NAMESPACE: &str = "options";

/// What an earlier version saved, by option.
#[derive(Default)]
pub struct Saved(Vec<(String, Vec<u8>)>);

impl Saved {
    /// Values as they are saved: a switch's one byte, or text.
    pub fn of(values: &[(&str, &[u8])]) -> Self {
        Self(values.iter().map(|(id, value)| ((*id).to_owned(), value.to_vec())).collect())
    }

    /// A text option's value, or `None` for one never changed.
    pub fn text(&self, id: &str) -> Option<&str> {
        std::str::from_utf8(&self.0.iter().find(|(own, _)| own == id)?.1).ok()
    }

    /// A switch's value, or `None` for one never changed.
    pub fn on(&self, id: &str) -> Option<bool> {
        Some(self.0.iter().find(|(own, _)| own == id)?.1 == [1])
    }
}

/// Saves the option `id` and any others `now` gives from what is saved of
/// the options `old`, unless `id` is saved already or `now` gives nothing.
/// Called before `Options::load`, which then finds them; an error leaves
/// the defaults, and the next start to try again.
pub fn take_over(host: Host, id: &str, old: &[&str], now: impl FnOnce(&Saved) -> Vec<(&'static str, String)>) {
    let _ = moved(host, id, old, now);
}

fn moved(host: Host, id: &str, old: &[&str], now: impl FnOnce(&Saved) -> Vec<(&'static str, String)>) -> Result<(), Status> {
    let storage = host.storage()?;
    let read = storage.begin_read(NAMESPACE)?;
    if read.get(id)?.is_some() {
        return Ok(());
    }
    let mut saved = Saved::default();
    for id in old {
        if let Some(value) = read.get(id)? {
            saved.0.push(((*id).to_owned(), value));
        }
    }
    drop(read);
    let values = if saved.0.is_empty() { Vec::new() } else { now(&saved) };
    if values.is_empty() {
        return Ok(());
    }
    let mut write = storage.begin_write(NAMESPACE)?;
    for (id, value) in values {
        write.put(id, value.as_bytes())?;
    }
    write.commit()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn what_was_saved_is_read() {
        let saved = Saved::of(&[("name", b"me"), ("on", &[1]), ("off", &[0])]);
        assert_eq!((saved.text("name"), saved.text("other")), (Some("me"), None));
        assert_eq!((saved.on("on"), saved.on("off"), saved.on("other")), (Some(true), Some(false), None));
    }
}
