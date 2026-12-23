//! Taking over what an earlier version of a plugin saved under options the
//! plugin no longer has.

use protoncord_phoenix_api::{Host, Status};

/// Where [`Options`](protoncord_phoenix_api::options::Options) keeps them.
const NAMESPACE: &str = "options";

/// Gives `take` what is saved under `ids`, options of an earlier version:
/// a text as it is, a switch as `on` or `off`, and one never saved as
/// nothing. They are forgotten once `take` says it has them, so what the
/// user does afterwards stays. `take` is not asked when none was saved.
pub fn take_over(host: Host, ids: &[&str], take: impl FnOnce(&[String]) -> bool) -> Result<(), Status> {
    let read = host.storage()?.begin_read(NAMESPACE)?;
    let saved = ids.iter().map(|id| read.get(id)).collect::<Result<Vec<_>, _>>()?;
    drop(read);
    if saved.iter().all(Option::is_none) || !take(&saved.into_iter().map(text).collect::<Vec<_>>()) {
        return Ok(());
    }
    let mut write = host.storage()?.begin_write(NAMESPACE)?;
    for id in ids {
        write.delete(id)?;
    }
    write.commit()
}

fn text(saved: Option<Vec<u8>>) -> String {
    match saved.as_deref() {
        Some([0]) => "off".to_owned(),
        Some([1]) => "on".to_owned(),
        _ => saved.and_then(|bytes| String::from_utf8(bytes).ok()).unwrap_or_default(),
    }
}

#[cfg(test)]
mod tests {
    use super::text;

    #[test]
    fn a_switch_and_a_text_are_read_as_they_were_saved() {
        assert_eq!(text(Some(vec![1])), "on");
        assert_eq!(text(Some(vec![0])), "off");
        assert_eq!(text(Some(b"spider, blood".to_vec())), "spider, blood");
        assert_eq!(text(None), "");
        assert_eq!(text(Some(vec![0xff, 0xfe])), "");
    }
}
