//! One-shot desktop previews. Plaintext here never enters the markdown or
//! row caches. The registered projector owns its preview for its lifetime.

use super::{HOOKS, PROJECTOR, looks_like_pcem, message_text};
use crate::{blocked_messages, events, session};
use protoncord_phoenix_api::{OK, Status, UNSUPPORTED};
use std::sync::{Arc, PoisonError};
use zeroize::Zeroizing;

pub(crate) type Handler =
    Arc<dyn Fn(u64, u64, u64, u64, &str) -> Option<Zeroizing<String>> + Send + Sync>;

pub(crate) fn set(generation: u64, handler: Option<Handler>) -> Status {
    if HOOKS.get().is_none() || !blocked_messages::installed() {
        return UNSUPPORTED;
    }
    let mut slot = PROJECTOR.write().unwrap_or_else(PoisonError::into_inner);
    let Some(projector) = slot.as_mut().filter(|p| p.generation == generation) else {
        return UNSUPPORTED;
    };
    projector.preview = handler;
    OK
}

/// Only use the displayed account, and decline when Phoenix associates the
/// conversation with another signed-in account.
fn account(channel: u64) -> Option<u64> {
    let current = session::account()?;
    (session::account_for(channel) == Some(current)).then_some(current)
}

/// Called only for a desktop notification allowed by Phoenix and by all
/// notification rules. A false result preserves Phoenix's normal notification.
///
/// # Safety
/// A non-null `msg` must point to a live Phoenix Message for this call.
pub(crate) unsafe fn shown(msg: *const u8) -> bool {
    if msg.is_null() {
        return false;
    }
    std::panic::catch_unwind(|| {
        // Never hold a registry lock while asking the plugin or Windows.
        let handler = PROJECTOR.try_read().ok()?.as_ref()?.preview.clone()?;
        // SAFETY: Phoenix is deciding whether to notify for this live message.
        let row = unsafe { message_text(msg) }?;
        deliver(row, &handler, account, |body| {
            let (owner, plugin) = {
                let slot = PROJECTOR.try_read().ok()?;
                let projector = slot.as_ref()?;
                // A reload or replacement while the callback ran cancels it.
                if !Arc::ptr_eq(projector.preview.as_ref()?, &handler) {
                    return None;
                }
                (projector.generation, projector.plugin.clone())
            };
            // SAFETY: message_text checked this live message and author.
            let (username, display) = unsafe { crate::render::author_names(msg) };
            let title = title(&username, display.as_deref());
            events::notify(owner, &plugin, &title, body, "", 0).ok()
        })
    })
    .is_ok_and(|result| result.is_some())
}

fn title(username: &str, display: Option<&str>) -> String {
    display
        .into_iter()
        .chain([username])
        .map(str::trim)
        .find(|name| !name.is_empty() && name.len() <= 200 && !name.contains(char::is_control))
        .map_or_else(
            || "🔒 Secure Messaging".to_owned(),
            |name| format!("🔒 {name} · Secure Messaging"),
        )
}

fn deliver(
    (channel, message, author, bytes): (u64, u64, u64, &[u8]),
    handler: &Handler,
    current: impl Fn(u64) -> Option<u64>,
    show: impl FnOnce(&str) -> Option<()>,
) -> Option<()> {
    if !looks_like_pcem(bytes) || bytes.starts_with(b"PCEK1:") || author == 0 {
        return None;
    }
    let account = current(channel)?;
    if account == 0 || account == author {
        return None;
    }
    let body = handler(
        account,
        channel,
        message,
        author,
        std::str::from_utf8(bytes).ok()?,
    )?;
    let body = body.trim();
    if body.is_empty()
        || body.len() > 4096
        || body.contains('\0')
        || current(channel) != Some(account)
    {
        return None;
    }
    show(body)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_title_uses_the_message_sender_without_a_directory_lookup() {
        assert_eq!(
            title("jolly", Some("Jolly 🎉")),
            "🔒 Jolly 🎉 · Secure Messaging"
        );
        assert_eq!(
            title("jolly", Some("bad\nname")),
            "🔒 jolly · Secure Messaging"
        );
        assert_eq!(title("", None), "🔒 Secure Messaging");
    }

    #[test]
    fn replaces_only_after_the_exact_message_opens_and_windows_accepts_it() {
        let row = (2, 3, 4, &b"PCEM3:example"[..]);
        let handler: Handler = Arc::new(|account, channel, message, author, text| {
            assert_eq!(
                (account, channel, message, author, text),
                (1, 2, 3, 4, "PCEM3:example")
            );
            Some(Zeroizing::new("Hello 👋".to_owned()))
        });
        for accepted in [false, true] {
            let result = deliver(
                row,
                &handler,
                |_| Some(1),
                |body| {
                    assert_eq!(body, "Hello 👋");
                    accepted.then_some(())
                },
            );
            assert_eq!(result.is_some(), accepted);
        }
        let calls = std::cell::Cell::new(0);
        let switched = |_| {
            calls.set(calls.get() + 1);
            Some(calls.get())
        };
        assert!(deliver(row, &handler, switched, |_| panic!("account changed")).is_none());
    }

    #[test]
    fn keeps_native_notifications_for_unrelated_messages_and_unavailable_previews() {
        let unexpected: Handler = Arc::new(|_, _, _, _, _| panic!("unexpected preview request"));
        let native = |_: &str| panic!("unexpected desktop preview");
        let row = (2, 3, 4, &b"PCEM2:example"[..]);
        for account in [None, Some(0), Some(4)] {
            assert!(deliver(row, &unexpected, |_| account, native).is_none());
        }
        for bytes in [&b"hello"[..], b"PCEK1:announcement", b"PCEM1:\xff"] {
            assert!(deliver((2, 3, 4, bytes), &unexpected, |_| Some(1), native).is_none());
        }
        for result in [None, Some(" "), Some("a\0b")] {
            let handler: Handler =
                Arc::new(move |_, _, _, _, _| result.map(|s| Zeroizing::new(s.to_owned())));
            assert!(deliver(row, &handler, |_| Some(1), native).is_none());
        }
    }
}
