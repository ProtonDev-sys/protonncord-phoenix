//! The settings page: the account's key and where it comes from, and what
//! opened messages show. Conversations are managed from their own locks.
use super::*;

/// What the vault is while it is first opened, and while no account is
/// signed in: neither is a problem, and both end by themselves.
pub(super) const OPENING: &str = "Opening your keys…";
pub(super) const SIGNING_IN: &str = "Waiting for Discord to sign in";

const ABOUT: &str = "Encrypt a DM or group from the lock in its message bar.";

/// Why opened messages cannot be shown in chat, apart from any problem with
/// the vault or a conversation, and what ends that. None if they can.
pub(super) fn display_warning(status: Status) -> Option<&'static str> {
    match status {
        protoncord_phoenix_api::OK => None,
        protoncord_phoenix_api::DENIED => Some("Allow Message display in Permissions to read encrypted messages"),
        protoncord_phoenix_api::UNSUPPORTED => Some("Encrypted messages can't be read until ProtonnCord is updated"),
        protoncord_phoenix_api::CONFLICT => Some("Another plugin shows encrypted messages already"),
        _ => Some("Restart Discord to read encrypted messages"),
    }
}

impl Shared {
    /// Notes whether the account's keys can be used. The page and the locks
    /// follow when that changed.
    pub(super) fn publish_readiness(&self, readiness: Result<u64>) {
        {
            let mut last = self.settings_readiness.lock().unwrap_or_else(PoisonError::into_inner);
            if *last == Some(readiness) {
                return;
            }
            *last = Some(readiness);
        }
        if let Err(reason) = readiness {
            // Said once for each reason: without it nothing but the page
            // and the lock tells why encryption is not there.
            self.host.log(LogLevel::INFO, reason);
        }
        self.publish();
        self.publish_composer();
    }

    pub(super) fn publish(&self) {
        let Ok(settings) = self.host.settings() else { return };
        let _ = settings.publish_page("Secure Messaging", ABOUT);
        let mut items = Vec::new();
        if let Some(title) = display_warning(self.projector_status.load(Ordering::Acquire)) {
            items.push(SettingsItem::Text { title, subtitle: "" });
        }
        let readiness = *self.settings_readiness.lock().unwrap_or_else(PoisonError::into_inner);
        let user = match readiness {
            Some(Ok(user)) => user,
            _ => {
                items.push(SettingsItem::Text { title: menu::trouble(self.readiness()).unwrap_or_default(), subtitle: "" });
                let _ = settings.set_items(&items);
                return;
            }
        };
        let own = self.fingerprint();
        let (fingerprint, links, notifications, import) = {
            let slot = self.lock();
            let account = slot.as_ref().filter(|account| account.user == user);
            (
                own.unwrap_or_else(str::to_owned),
                account.map(|account| (format!("link_previews:{user}"), account.state.link_previews)),
                account.map(|account| (format!("previews:{user}"), account.state.notification_previews)),
                account.is_some_and(|account| {
                    !account.state.shared_identity && account.legacy_status != LegacyVaultStatus::NotFound
                }),
            )
        };
        let notice = self.notices.lock().unwrap_or_else(PoisonError::into_inner).get(user, 0).cloned();
        items.push(SettingsItem::Section { title: "Your key", subtitle: "" });
        if let Some(notice) = &notice {
            items.push(SettingsItem::Text { title: &notice.text, subtitle: "" });
        }
        items.push(SettingsItem::Text { title: &fingerprint, subtitle: "" });
        items.push(SettingsItem::Button { id: "onekey", title: "OneKey", subtitle: "", label: "Set up" });
        if import {
            items.push(SettingsItem::Button { id: "import", title: "Old ProtonnCord", subtitle: "", label: "Import" });
        }
        items.push(SettingsItem::Section { title: "Messages", subtitle: "" });
        if let Some((id, checked)) = &links {
            items.push(SettingsItem::Switch {
                id,
                title: "Link previews",
                subtitle: "Shows Discord the links",
                checked: *checked,
            });
        }
        items.push(self.preview_setting(notifications.as_ref()));
        let _ = settings.set_items(&items);
    }

    /// Runs `operation` on a worker, without the account lock held across
    /// the Windows dialog or the device's confirmation. The page says how
    /// it goes.
    pub(super) fn queue_hardware(self: &Arc<Self>, operation: fn(&Self, u64) -> Result<()>, progress: &str) -> Result<()> {
        let user = self.user()?;
        let tasks = self.host.tasks().map_err(|_| "Secure Messaging is stopping")?;
        if self.hardware_pending.swap(true, Ordering::AcqRel) {
            return Err("Your key is already being set up");
        }
        self.say(user, progress);
        let shared = self.clone();
        let task = tasks.spawn(move || {
            struct Clear<'a>(&'a AtomicBool);
            impl Drop for Clear<'_> {
                fn drop(&mut self) {
                    self.0.store(false, Ordering::Release);
                }
            }
            let pending = Clear(&shared.hardware_pending);
            let result = operation(&shared, user);
            drop(pending);
            if let Err(reason) = result {
                shared.host.log(LogLevel::WARN, reason);
            }
            shared.say(user, result.err().unwrap_or_default());
            // Conversations may now wait for the new key to be shared.
            shared.publish_composer();
        });
        match task {
            Ok(task) => {
                task.detach();
                Ok(())
            }
            Err(_) => {
                self.hardware_pending.store(false, Ordering::Release);
                Err("The key could not be set up. Try again")
            }
        }
    }

    /// Shows `text` on `user`'s settings page; nothing if it is empty.
    pub(super) fn say(&self, user: u64, text: &str) {
        self.notices.lock().unwrap_or_else(PoisonError::into_inner).set(user, 0, text, false);
        self.publish();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_display_problem_says_what_to_do_about_it() {
        use protoncord_phoenix_api::{CONFLICT, DENIED, ERROR, OK, UNSUPPORTED};
        assert_eq!(display_warning(OK), None);
        for (status, action) in
            [(UNSUPPORTED, "updated"), (DENIED, "Permissions"), (CONFLICT, "Another plugin"), (ERROR, "Restart Discord")]
        {
            assert!(display_warning(status).unwrap().contains(action));
        }
    }
}
