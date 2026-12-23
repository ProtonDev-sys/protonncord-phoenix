//! Options that took the place of others: what an earlier version of a
//! plugin saved under other names is taken over once, so an update keeps
//! what the user set.

use protoncord_phoenix_api::{
    Host, Status,
    options::{MAX_TABLE, table_text},
};

/// Where `Options` keeps a plugin's values.
const NAMESPACE: &str = "options";

/// A switch that is on, as it is saved.
pub const ON: &str = "\u{1}";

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

/// The text saved under `id`, if there is one: for what a plugin keeps
/// beside its options.
pub fn text(host: Host, id: &str) -> Option<String> {
    String::from_utf8(host.storage().ok()?.begin_read(NAMESPACE).ok()?.get(id).ok()??).ok()
}

/// Saves `text` under `id`.
pub fn write(host: Host, id: &str, text: &str) -> Result<(), Status> {
    let mut write = host.storage()?.begin_write(NAMESPACE)?;
    write.put(id, text)?;
    write.commit()
}

/// The table `id` with `rows` in it, as `take_over` is given it, or
/// nothing for no rows.
pub fn table<R: AsRef<[C]>, C: AsRef<str>>(id: &'static str, rows: &[R]) -> Vec<(&'static str, String)> {
    if rows.is_empty() { Vec::new() } else { vec![(id, table_text(rows))] }
}

/// As many of `rows`, from the first, as one table holds.
pub fn that_fit<R: AsRef<[C]>, C: AsRef<str>>(rows: &[R]) -> &[R] {
    let mut size = 0;
    let over = rows.iter().position(|row| {
        // And what parts it from the next.
        size += table_text(std::slice::from_ref(row)).len() + 1;
        size > MAX_TABLE + 1
    });
    &rows[..over.unwrap_or(rows.len())]
}

/// What a text option listed with commas, as a table's rows of one cell.
pub fn listed(text: Option<&str>) -> Vec<[&str; 1]> {
    text.unwrap_or_default().split(',').map(str::trim).filter(|entry| !entry.is_empty()).map(|entry| [entry]).collect()
}

/// Saves the option `id` and any others `now` gives from what is saved of
/// the options `old`, unless `id` is saved already or `now` gives nothing.
/// A switch is given as [`ON`].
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
        assert_eq!(Saved::of(&[("on", ON.as_bytes())]).on("on"), Some(true));
    }

    #[test]
    fn a_table_takes_the_rows_it_has_room_for() {
        let rows = vec![["a".repeat(9_999), "b".repeat(5_999)]; 3];
        assert_eq!(that_fit(&rows).len(), 2);
        assert!(table_text(that_fit(&rows)).len() <= MAX_TABLE);
        assert_eq!(that_fit(&rows[..2]).len(), 2);
        let full = [[ "a".repeat(MAX_TABLE) ]];
        assert_eq!(that_fit(&full).len(), 1);
    }

    #[test]
    fn a_list_becomes_a_tables_rows() {
        assert_eq!(listed(Some(" spider,, blood ")), [["spider"], ["blood"]]);
        assert_eq!(table("words", &listed(None)), []);
        assert_eq!(table("words", &listed(Some("a,b"))), [("words", "a\u{1e}b".to_owned())]);
    }
}
