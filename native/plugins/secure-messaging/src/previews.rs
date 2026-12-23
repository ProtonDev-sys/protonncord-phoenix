//! Opt-in Windows notification text. Only the notification's exact message
//! and account are eligible. No file work, vault access or calls to the host
//! while Phoenix waits for the preview.
use super::*;

impl Shared {
    pub(super) fn register_previews(&self) {
        let keys = Arc::downgrade(&self.keys);
        let registered = self
            .messaging
            .set_notification_preview(move |user, channel, message, author, wire| {
                keys.upgrade()?
                    .notification_preview(user, channel, message, author, wire)
            });
        let status = registered.err().unwrap_or(protoncord_phoenix_api::OK);
        self.preview_status.store(status, Ordering::Release);
    }

    pub(super) fn preview_setting<'a>(&self, setting: Option<&'a (String, bool)>) -> SettingsItem<'a> {
        let title = "Text in notifications";
        let unavailable = match self.preview_status.load(Ordering::Acquire) {
            protoncord_phoenix_api::OK => None,
            protoncord_phoenix_api::DENIED => Some("Allow Notifications in Permissions first"),
            _ => Some("Not in this version of ProtonnCord"),
        };
        match setting.filter(|_| unavailable.is_none()) {
            Some((id, checked)) => SettingsItem::Switch { id, title, subtitle: "", checked: *checked },
            None => SettingsItem::Text { title, subtitle: unavailable.unwrap_or_default() },
        }
    }

    pub(super) fn set_previews(&self, id: &str, enabled: bool) -> Result<()> {
        if self.preview_status.load(Ordering::Acquire) != protoncord_phoenix_api::OK {
            return Err("Not in this version of ProtonnCord");
        }
        // A click queued before an account switch must not opt in the next account.
        let user = self.user()?;
        let mut slot = self.lock();
        let account = slot
            .as_mut()
            .filter(|a| a.user == user && id == format!("previews:{user}"))
            .ok_or("The signed-in account changed")?;
        let mut next = account.state.clone();
        next.notification_previews = enabled;
        // Off holds even if it could not be written.
        if enabled { account.save(next) } else { account.save_restrictions(next) }
    }
}

impl Keys {
    fn notification_preview(&self, user: u64, channel: u64, message: u64, author: u64, wire: &str) -> Option<String> {
        let state = self.get(user)?;
        if !state.notification_previews || user == author || !pcem::timestamp((message >> 22) + 1_420_070_400_000) {
            return None;
        }
        let (envelope, plain) = open_exact_row(&state, &user.to_string(), channel, &author.to_string(), message, wire)?;
        if state.live_conflict(message, &envelope) {
            return None;
        }
        let content = pcem::attachment::parse(&plain).ok()?;
        if content.detached.is_some() {
            // Its text is in a file nobody waits for here.
            return Some("Encrypted message".into());
        }
        let text = zeroize::Zeroizing::new(files::with_stickers(content.text, &content.stickers));
        if text.trim().is_empty() && content.bundle.is_some() {
            return Some("Encrypted attachment".into());
        }
        preview_line(&text)
    }
}

/// The Windows balloon holds 255 UTF-16 units plus a terminating NUL.
/// Windows cannot conceal Discord spoilers, so keep the generic preview.
fn preview_line(text: &str) -> Option<String> {
    if text.contains("||") {
        return None;
    }
    // At most 255 units of at most 3 bytes each: the line never grows past
    // this, so no copy of its text is left behind by a reallocation.
    let mut line = String::with_capacity(255 * 3);
    let mut space = false;
    let mut units = 0;
    for ch in text.chars() {
        if ch.is_whitespace() || ch.is_control() {
            space = !line.is_empty();
            continue;
        }
        units += usize::from(space) + ch.len_utf16();
        if units > 255 {
            break;
        }
        if space {
            line.push(' ');
            space = false;
        }
        line.push(ch);
    }
    (!line.is_empty()).then_some(line)
}

#[cfg(test)]
mod tests {
    use super::*;

    const ALICE: &str = "1100000000000000001";
    const BOB: &str = "1100000000000000002";
    const CAROL: &str = "1100000000000000003";
    const CHANNEL: &str = "1200000000000000001";

    fn identity() -> pcem::Identity {
        pcem::Identity::generate(pcem::now()).unwrap()
    }

    fn recipient(sender: &pcem::Identity) -> State {
        let mut state = State::new(identity());
        let public = sender.public(BOB).unwrap();
        let now = pcem::now();
        state.observe_announcement(public.clone(), now, now, now);
        state.verify(BOB, &public.fingerprint).unwrap();
        state
    }

    #[test]
    fn only_the_opted_in_recipient_gets_the_authenticated_message() {
        let user = ALICE.parse().unwrap();
        let author = BOB.parse().unwrap();
        let channel = CHANNEL.parse().unwrap();
        let other = CAROL.parse().unwrap();
        let now = pcem::now();
        let message = ((now - 1_420_070_400_000) << 22) | 1;
        let bob = identity();
        let mut alice = recipient(&bob);
        let public = alice.identity.public(ALICE).unwrap();
        let wire = pcem::encrypt(&bob, BOB, CHANNEL, &[public], "hello\n Alice", &[], now, 1).unwrap();
        let keys = Keys::default();
        let preview = || keys.notification_preview(user, channel, message, author, &wire);
        assert_eq!(preview(), None);
        keys.set(user, Arc::new(alice.clone()));
        assert_eq!(preview(), None);
        alice.notification_previews = true;
        keys.set(user, Arc::new(alice.clone()));
        assert_eq!(preview().as_deref(), Some("hello Alice"));
        assert_eq!(inline_label(&wire).as_deref(), Some("🔒 Encrypted message"));

        let mut carol = recipient(&bob);
        carol.notification_previews = true;
        keys.set(other, Arc::new(carol));
        for (account, room, id, from) in [
            (other, channel, message, author),
            (user, channel, message, other),
            (user, channel + 1, message, author),
            (user, channel, 0, author),
            (user, channel, 7, author),
            (user, 0, message, author),
            (user, channel, message, 0),
            (0, channel, message, author),
        ] {
            assert_eq!(keys.notification_preview(account, room, id, from, &wire), None);
        }
        let own = pcem::encrypt(&alice.identity, ALICE, CHANNEL, &[], "mine", &[], now, 2).unwrap();
        assert_eq!(keys.notification_preview(user, channel, message, user, &own), None);
        let envelope = parsed::Parsed::parse(&wire, CHANNEL, BOB).unwrap();
        let row = Incoming {
            channel: CHANNEL,
            author: BOB,
            message: &message.to_string(),
            content: &wire,
            created: now,
            edited: None,
        };
        alice.record(&row, &envelope).unwrap();
        keys.set(user, Arc::new(alice.clone()));
        assert!(preview().is_some());
        assert_eq!(
            keys.notification_preview(user, channel, message + 1, author, &wire),
            None
        );
        alice.observe_announcement(identity().public(BOB).unwrap(), now, now + 100, now);
        let public = alice.identity.public(ALICE).unwrap();
        keys.set(user, Arc::new(alice));
        // What was sent before the new key was posted is still his. What
        // comes with the old one after it may be anyone's.
        assert!(preview().is_some());
        let late = pcem::encrypt(&bob, BOB, CHANNEL, &[public], "late", &[], now + 200, 3).unwrap();
        let posted = ((now + 200 - 1_420_070_400_000) << 22) | 1;
        assert_eq!(keys.notification_preview(user, channel, posted, author, &late), None);
    }

    #[test]
    fn captions_are_read_without_opening_or_displaying_file_data() {
        let bob = identity();
        let mut alice = recipient(&bob);
        alice.notification_previews = true;
        let public = alice.identity.public(ALICE).unwrap();
        let keys = Keys::default();
        let user = ALICE.parse().unwrap();
        keys.set(user, Arc::new(alice));
        let now = pcem::now();
        let message = ((now - 1_420_070_400_000) << 22) | 1;
        let preview = |text: &str| {
            let wire = pcem::encrypt(&bob, BOB, CHANNEL, std::slice::from_ref(&public), text, &[], now, 1).unwrap();
            keys.notification_preview(user, CHANNEL.parse().unwrap(), message, BOB.parse().unwrap(), &wire)
        };
        let file = pcem::attachment::File {
            name: "photo.png",
            mime: "image/png",
            data: b"photo",
            spoiler: true,
        };
        let (descriptor, _) = pcem::attachment::seal(CHANNEL, BOB, "a caption", &[file]).unwrap();
        assert_eq!(preview(&descriptor).as_deref(), Some("a caption"));
        let bare = pcem::attachment::retext(&descriptor, "").unwrap();
        assert_eq!(preview(&bare).as_deref(), Some("Encrypted attachment"));
        let parts: serde_json::Value = serde_json::from_str(&descriptor[6..]).unwrap();
        let detached = format!("PCET1:{}", serde_json::json!([parts[1], 0]));
        assert_eq!(preview(&detached).as_deref(), Some("Encrypted message"));
        assert_eq!(preview("PCEA2:broken"), None);
        assert_eq!(preview("Please hide ||this spoiler||"), None);
    }

    #[test]
    fn a_preview_fits_the_windows_utf16_limit_and_stays_on_one_line() {
        assert_eq!(preview_line(" \t\r\0 \n "), None);
        assert_eq!(preview_line("a\0 \n\tb  ").as_deref(), Some("a b"));
        let long = format!("{}🌱x", "a".repeat(253));
        let shown = preview_line(&long).unwrap();
        assert_eq!(shown.encode_utf16().count(), 255);
        assert!(shown.ends_with('🌱'));
        assert_eq!(preview_line(&"🌱".repeat(130)), Some("🌱".repeat(127)));
        assert_eq!(preview_line(&format!("{long} ||spoiler||")), None);
    }

    #[test]
    fn older_vaults_default_to_off_and_import_keeps_the_local_preference() {
        let mut state = State::new(identity());
        let old = serde_json::to_value(&state).unwrap();
        assert!(old.get("notificationPreviews").is_none());
        state = serde_json::from_value(old).unwrap();
        assert!(!state.notification_previews);
        for enabled in [false, true] {
            state.notification_previews = enabled;
            let mut imported = State::new(identity());
            imported.notification_previews = !enabled;
            state.merge_import(imported, ALICE).unwrap();
            let saved = serde_json::to_vec(&state).unwrap();
            state = serde_json::from_slice(&saved).unwrap();
            assert_eq!(state.notification_previews, enabled);
        }
    }
}
