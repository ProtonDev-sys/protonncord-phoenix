use super::*;
use serde_json::json;
use sha2::{Digest, Sha256};
use std::cell::Cell;

/// An operator supplies one account, one conversation and a ciphertext-only
/// history page. Exercise the same acceptance and decryption checks as the
/// chat. All replay updates stay in the local State value.
#[test]
#[ignore = "requires explicitly selected local PCEM vault and ciphertext page"]
fn check_selected_history_page_read_only() {
    let account = std::env::var("PCEM_CHECK_ACCOUNT").unwrap();
    let channel = std::env::var("PCEM_CHECK_CHANNEL").unwrap();
    assert!(pcem::snowflake(&account) && pcem::snowflake(&channel));
    let path = PathBuf::from(std::env::var_os("APPDATA").unwrap())
        .join("ProtonnCord/data/protonncord.secure-messaging/pcem")
        .join(&account)
        .join("state.bin");
    let mut state = Vault::read_snapshot(&path, &account, crate::vault::Windows::Direct).unwrap().expect("missing plugin state");
    let page = std::fs::read(std::env::var_os("PCEM_CHECK_PAGE").unwrap()).unwrap();
    let rows: Vec<DiscordMessage> = serde_json::from_slice(&page).unwrap();
    assert!((1..=50).contains(&rows.len()));
    assert!(rows.iter().all(|r| r.channel_id.as_ref() == Some(&channel)
        && ["PCEM1:", "PCEM2:", "PCEM3:"].iter().any(|prefix| r.content.starts_with(prefix))));
    let peers = state.conversations.get(&channel).expect("channel has no saved conversation")
        .snapshot.participant_user_ids.clone();
    let sampled = rows.len();
    let (_, accepted) = accept_history(&mut state, &account, &channel, &peers, rows);
    let mut renderable = 0;
    let mut bundles = 0;
    let file_map: std::collections::HashMap<u64, PathBuf> = match std::env::var_os("PCEM_CHECK_FILES") {
        Some(path) => serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap(),
        None => Default::default(),
    };
    let mut opened_files = 0;
    for row in &accepted {
        let record = row.incoming(&channel).unwrap();
        let envelope = state.parse(&row.content, &channel, &row.author.id).unwrap();
        assert!(state.current_record(&record, &envelope));
        let plain = state.open_message(&account, &record, &envelope).unwrap();
        if let Ok(content) = attachment::parse(&plain) {
            renderable += 1;
            bundles += usize::from(content.bundle.is_some());
            if !file_map.is_empty() && let Some(bundle) = &content.bundle {
                use std::io::Read;
                let opened = download_files(bundle, &row.attachments, channel.parse().unwrap(),
                    &row.author.id, || true, |id, _, size| {
                        let path = file_map.get(&id).ok_or("Missing selected ciphertext")?;
                        let mut bytes = Vec::new();
                        std::fs::File::open(path).map_err(|_| "Cannot open ciphertext")?
                            .take(size as u64 + 1).read_to_end(&mut bytes)
                            .map_err(|_| "Cannot read ciphertext")?;
                        Ok(bytes)
                    }).expect("Encrypted file authentication failed");
                opened_files += opened.len();
            }
        }
    }
    println!("sampled={sampled} verified={} renderable={renderable} bundles={bundles} opened_files={opened_files}", accepted.len());
    assert_eq!(opened_files, file_map.len());
    assert_eq!(renderable, sampled, "some selected records could not be displayed");
}

#[test]
fn outbound_only_releases_ciphertext_after_saving_counter() {
    let temp = tempfile::tempdir().unwrap();
    let fixture: serde_json::Value = serde_json::from_str(include_str!(
        "../../../../secure-messaging-pcem/tests/fixtures/ts-vectors.json"
    ))
    .unwrap();
    let user = fixture["aliceId"].as_str().unwrap();
    let peer = fixture["bobId"].as_str().unwrap();
    let channel = fixture["channel"].as_str().unwrap();
    let (vault, _) = Vault::open(temp.path(), user, crate::vault::Windows::Direct).unwrap();
    let alice = State::new(serde_json::from_value(fixture["alice"].clone()).unwrap());
    let mut account = Account::new(user.parse().unwrap(), vault, alice, Default::default(), LegacyVaultStatus::NotFound);
    let snapshot = Snapshot {
        kind: Kind::Dm,
        participant_user_ids: vec![peer.to_owned()],
    };
    account
        .state
        .configure(channel, snapshot.clone(), &snapshot.participant_user_ids)
        .unwrap();
    let caption = "PCEA2:literal markdown **bold** https://example.invalid/private";
    assert!(account.seal_text(channel, caption).is_err());
    let identity: pcem::Identity = serde_json::from_value(fixture["bob"].clone()).unwrap();
    let public = identity.public(peer).unwrap();
    let fp = public.fingerprint.clone();
    let now = pcem::now();
    account.state.observe_announcement(public, now, now, now);
    account.state.verify(peer, &fp).unwrap();
    for count in 1..=2 {
        let wire = account.seal_composer_text(channel, caption, || {
            panic!("a verified direct message requested group membership")
        }).unwrap();
        assert!(pcem::is_wire(&wire) && !wire.contains("private"));
        let env = pcem::Envelope::parse(&wire, channel, user).unwrap();
        assert_eq!(env.counter(), count);
        let plain = env
            .decrypt(
                &identity,
                peer,
                &account.state.identity.public(user).unwrap(),
            )
            .unwrap();
        assert!(attachment::parse(&plain).unwrap().text == caption);
    }
    account.state.conversations.get_mut(channel).unwrap().snapshot.kind = Kind::GroupDm;
    let counter = account.state.send_counter;
    assert_eq!(
        account.seal_composer_text(channel, caption, || Err("no authorized roster")),
        Err("no authorized roster")
    );
    assert_eq!(account.state.send_counter, counter);
    // Pausing keeps the host protection request and blocks both text and an
    // attachment descriptor without spending a counter, even after restart.
    account.state.conversations.get_mut(channel).unwrap().snapshot.kind = Kind::Dm;
    let pending = Destination {
        user: account.user,
        channel: channel.parse().unwrap(),
        chat: account.state.conversations[channel].clone(),
    };
    assert!(pending.check(&account).is_ok());
    let mut paused = account.state.clone();
    paused.pause(channel).unwrap();
    account.save(paused).unwrap();
    assert!(pending.check(&account).is_err());
    assert!(account.seal_text(channel, "paused").is_err());
    assert!(account.seal_body(channel, "PCEA2:attachment", &[]).is_err());
    assert_eq!(account.state.send_counter, counter);
    drop(account);
    let (vault, stored) = Vault::open(temp.path(), user, crate::vault::Windows::Direct).unwrap();
    let state = stored.unwrap();
    // The file was written for the first message, ahead of the ones after
    // it, and no other write took that back: a restart reuses no counter.
    let counter = state.send_counter;
    assert_eq!(counter, 1 + COUNTERS_AHEAD);
    assert!(state.conversations[channel].protected());
    assert_eq!(state.channel_status(channel), ChannelStatus::Paused);
    let mut state = state;
    let action = state.resume_id(user.parse().unwrap(), channel).unwrap();
    state.resume(user.parse().unwrap(), channel, snapshot, &action).unwrap();
    assert_eq!(state.channel_status(channel), ChannelStatus::On);
    let mut account = Account::new(user.parse().unwrap(), vault, state, Default::default(), LegacyVaultStatus::NotFound);
    let path = temp.path().join("pcem").join(user).join("state.bin");
    std::fs::rename(&path, path.with_extension("bak")).unwrap();
    std::fs::create_dir(&path).unwrap();
    account.pending_history.verified =
        Some((channel.parse().unwrap(), [0; 32], Default::default(), std::time::Instant::now()));
    assert!(account.seal_text(channel, caption).is_err());
    assert!(account.pending_history.verified.is_none(), "failed save invalidates verified history");
    assert!(account.write_failed && account.seal_text(channel, caption).is_err());
    // A failed opt-in must not enable previews in the published snapshot.
    let mut attempted = account.state.clone();
    attempted.notification_previews = true;
    assert!(account.save(attempted).is_err());
    assert!(!account.state.notification_previews);
    assert!(account.keys.get(account.user).is_none_or(|published| !published.notification_previews));
    assert_eq!(account.state.send_counter, counter);
    let mut paused = account.state.clone();
    paused.pause(channel).unwrap();
    assert!(account.save_restrictions(paused).is_err());
    let mut resumed = account.state.clone();
    let action = resumed.resume_id(account.user, channel).unwrap();
    let roster = resumed.conversations[channel].snapshot.clone();
    resumed.resume(account.user, channel, roster, &action).unwrap();
    assert!(account.save(resumed).is_err());
    assert_eq!(account.state.channel_status(channel), ChannelStatus::Paused);
    assert_eq!(account.keys.get(account.user).unwrap().channel_status(channel), ChannelStatus::Paused);
    // A failed trust decision must not leak into the projection snapshot.
    let other = "1100000000000000098";
    let public = pcem::Identity::generate(now).unwrap().public(other).unwrap();
    let fingerprint = public.fingerprint.clone();
    let mut approved = account.state.clone();
    approved.observe_announcement(public, now, now, now);
    approved.verify(other, &fingerprint).unwrap();
    assert!(account.save(approved).is_err());
    assert!(!account.state.trusted_peers.contains_key(other));
    assert!(!account.keys.get(account.user).unwrap().trusted_peers.contains_key(other));
    // A later successful flush must not silently apply the failed Resume.
    std::fs::remove_dir(&path).unwrap();
    account.save_restrictions(account.state.clone()).unwrap();
    assert!(!account.write_failed);
    assert!(account.seal_text(channel, caption).is_err());
    drop(account);
    let (_, stored) = Vault::open(temp.path(), user, crate::vault::Windows::Direct).unwrap();
    let restored = stored.unwrap();
    assert_eq!(restored.channel_status(channel), ChannelStatus::Paused);
    assert!(!restored.trusted_peers.contains_key(other));
}

#[test]
fn a_group_send_goes_to_who_is_still_there_and_never_to_a_newcomer() {
    let (user, bob, carol, dan) = ("1250000000000000001", "1250000000000000002", "1250000000000000003", "1250000000000000004");
    let channel = "1250000000000000009";
    let temp = tempfile::tempdir().unwrap();
    let (vault, _) = Vault::open(temp.path(), user, crate::vault::Windows::Direct).unwrap();
    let now = pcem::now();
    let mut state = State::new(pcem::Identity::generate(now).unwrap());
    for id in [bob, carol, dan] {
        let key = pcem::Identity::generate(now).unwrap().public(id).unwrap();
        state.observe_announcement(key.clone(), now, now, now);
        state.verify(id, &key.fingerprint).unwrap();
    }
    let group = |ids: &[&str]| Snapshot {
        kind: Kind::GroupDm,
        participant_user_ids: ids.iter().map(|id| id.to_string()).collect(),
    };
    state.configure(channel, group(&[bob, carol]), &[bob.into(), carol.into()]).unwrap();
    let mut account = Account::new(user.parse().unwrap(), vault, state, Default::default(), LegacyVaultStatus::NotFound);
    // Carol left and Dan joined since the last message.
    let wire = account.seal_composer_text(channel, "hello", || Ok(group(&[bob, dan]))).unwrap();
    let envelope = pcem::Envelope::parse(&wire, channel, user).unwrap();
    assert_eq!(envelope.recipient_ids().collect::<Vec<_>>(), [bob]);
    assert_eq!(account.seal_composer_text(channel, "hello", || Ok(group(&[dan]))), Err("No recipients"));
    let counter = account.state.send_counter;
    drop(account);
    let (_, stored) = Vault::open(temp.path(), user, crate::vault::Windows::Direct).unwrap();
    let stored = stored.unwrap();
    assert!(stored.conversations[channel].selected_recipients.is_empty() && stored.conversations[channel].protected());
    assert!(stored.send_counter >= counter);
}

/// Discord's largest group, each of the others mentioned in a long text.
#[test]
fn a_full_group_is_mentioned_as_far_as_the_envelope_has_room() {
    let (user, channel) = ("1250000000000000001", "1250000000000000009");
    let temp = tempfile::tempdir().unwrap();
    let (vault, _) = Vault::open(temp.path(), user, crate::vault::Windows::Direct).unwrap();
    let now = pcem::now();
    let mut state = State::new(pcem::Identity::generate(now).unwrap());
    let others: Vec<String> = (0..9).map(|index| format!("12500000000000001{index:02}")).collect();
    for id in &others {
        let key = pcem::Identity::generate(now).unwrap().public(id).unwrap();
        state.observe_announcement(key.clone(), now, now, now);
        state.verify(id, &key.fingerprint).unwrap();
    }
    let group = Snapshot { kind: Kind::GroupDm, participant_user_ids: others.clone() };
    state.configure(channel, group, &others).unwrap();
    let mut account = Account::new(user.parse().unwrap(), vault, state, Default::default(), LegacyVaultStatus::NotFound);
    let long: String = others.iter().map(|id| format!("<@{id}> ")).chain(["x".repeat(5000)]).collect();
    assert_eq!(account.seal_text(channel, &long), Err(crate::TOO_LONG), "it is for a file");
    let counter = account.state.send_counter;
    let (body, _) = attachment::seal_detached(channel, user, &long, &[]).unwrap();
    let wire = account.seal_body(channel, &body, &others).unwrap();
    assert!(wire.encode_utf16().count() <= pcem::MAX_TEXT);
    let envelope = pcem::Envelope::parse(&wire, channel, user).unwrap();
    let mentioned = envelope.mentions();
    eprintln!("{} of 9 mentioned in {} characters", mentioned.len(), wire.len());
    assert!((7..=9).contains(&mentioned.len()) && mentioned.iter().all(|id| others.contains(id)));
    assert_eq!(envelope.recipient_ids().count(), 9);
    assert_eq!(account.state.send_counter, counter + 1);
}

#[test]
fn share_is_offered_until_everyone_is_seen_to_have_the_key_in_use() {
    let (user, bob, channel) = ("1250000000000000001", "1250000000000000002", "1250000000000000009");
    let now = pcem::now();
    let theirs = pcem::Identity::generate(now).unwrap();
    let mut state = State::new(pcem::Identity::generate(now).unwrap());
    let key = theirs.public(bob).unwrap();
    state.observe_announcement(key.clone(), now, now, now);
    state.verify(bob, &key.fingerprint).unwrap();
    let message = |author: &str, content: String| DiscordMessage {
        attachments: Vec::new(),
        channel_id: Some(channel.into()),
        id: "1250000000000000011".into(),
        author: DiscordAuthor { id: author.into() },
        content,
        edited_timestamp: None,
    };
    let mine = state.identity.public(user).unwrap();
    let to_me = message(bob, pcem::encrypt(&theirs, bob, channel, &[mine], "hi", &[], now, 1).unwrap());
    let card = message(user, pcem::announce(&state.identity, user).unwrap());
    let members = [bob.to_owned()];
    let have = |state: &State, opened: &[DiscordMessage]| crate::all_have_key(state, user, channel, &members, opened);
    assert!(have(&state, std::slice::from_ref(&to_me)));
    assert!(!have(&state, &[]) && !have(&state, std::slice::from_ref(&card)));
    let posted = |state: &State, by: &str| crate::own_key_posted(state, user, &[DiscordMessage { author: DiscordAuthor { id: by.into() }, ..card.clone() }]);
    assert!(posted(&state, user) && !posted(&state, bob));
    assert!(!crate::own_key_posted(&state, user, std::slice::from_ref(&to_me)));
    // What they have, or was posted, is an old key once it is replaced.
    state.replace_identity(pcem::Identity::generate(now).unwrap(), user, now).unwrap();
    assert!(!have(&state, &[to_me]) && !posted(&state, user));
}

#[test]
fn edits_reseal_own_messages_like_the_electron_client() {
    let temp = tempfile::tempdir().unwrap();
    let fixture: serde_json::Value = serde_json::from_str(include_str!(
        "../../../../secure-messaging-pcem/tests/fixtures/ts-vectors.json"
    ))
    .unwrap();
    let user = fixture["aliceId"].as_str().unwrap();
    let peer = fixture["bobId"].as_str().unwrap();
    let channel = fixture["channel"].as_str().unwrap();
    let (vault, _) = Vault::open(temp.path(), user, crate::vault::Windows::Direct).unwrap();
    let state = State::new(serde_json::from_value(fixture["alice"].clone()).unwrap());
    let mut account = Account::new(user.parse().unwrap(), vault, state, Default::default(), LegacyVaultStatus::NotFound);
    let snapshot = Snapshot {
        kind: Kind::Dm,
        participant_user_ids: vec![peer.to_owned()],
    };
    account
        .state
        .configure(channel, snapshot.clone(), &snapshot.participant_user_ids)
        .unwrap();
    let bob: pcem::Identity = serde_json::from_value(fixture["bob"].clone()).unwrap();
    let bob_public = bob.public(peer).unwrap();
    let now = pcem::now();
    account.state.observe_announcement(bob_public.clone(), now, now, now);
    account.state.verify(peer, &bob_public.fingerprint).unwrap();
    let alice = account.state.identity.public(user).unwrap();
    let dm = || -> Result<Snapshot> { panic!("a direct message requested group membership") };
    let row = |id: &str, author: &str, content: &str, files: usize| DiscordMessage {
        id: id.into(),
        channel_id: Some(channel.into()),
        author: DiscordAuthor { id: author.into() },
        content: content.into(),
        edited_timestamp: None,
        attachments: (0..files)
            .map(|index| {
                serde_json::from_value(json!({
                    "id": format!("12500000000000001{index:02}"),
                    "filename": format!("pc-test-{index}.pcaf"),
                    "size": 128,
                    "url": "https://cdn.discordapp.com/attachments/1/2/pc-test.pcaf",
                }))
                .unwrap()
            })
            .collect(),
    };
    let read = |wire: &str| {
        let envelope = pcem::Envelope::parse(wire, channel, user).unwrap();
        let plain = envelope.decrypt(&bob, peer, &alice).unwrap();
        (envelope, plain)
    };

    // Text: the edit is a new envelope with a later counter and its own mentions.
    let sent = account.seal_text(channel, "first").unwrap();
    let original = row("1250000000000000010", user, &sent, 0);
    let edited = format!("PCEA2:second <@{peer}>");
    let wire = account.seal_edit(channel, &original, &edited, dm).unwrap();
    let (envelope, plain) = read(&wire);
    assert_eq!(attachment::parse(&plain).unwrap().text, edited);
    assert!(envelope.counter() > read(&sent).0.counter() && !wire.contains("second"));
    assert_eq!(envelope.mentions(), [peer.to_owned()]);
    // The editor opens with what was written, before and after the edit.
    let open = |state: &State, id: u64, wire: &str| crate::editable_text(state, user, channel, id, wire);
    assert_eq!(open(&account.state, 1250000000000000010, &sent).as_deref(), Some("first"));
    assert_eq!(open(&account.state, 1250000000000000010, &wire), Some(edited.clone()));
    // The reader that accepted the original accepts the edit and never goes back.
    let mut after = row("1250000000000000010", user, &wire, 0);
    after.edited_timestamp = Some("2099-01-01T00:00:00Z".into());
    // A separate reader has its own live replay window. Cloning an
    // account snapshot intentionally shares the sender's window.
    let mut reader_state: State = serde_json::from_slice(&serde_json::to_vec(&account.state).unwrap()).unwrap();
    let mut accept = |rows| accept_history(&mut reader_state, user, channel, &snapshot.participant_user_ids, rows).1;
    assert_eq!(accept(vec![original.clone()]).len(), 1);
    assert_eq!(accept(vec![after]).len(), 1);
    assert!(accept(vec![original.clone()]).is_empty());
    assert_eq!(open(&reader_state, 1250000000000000010, &sent), None);
    assert_eq!(open(&reader_state, 1250000000000000010, &wire), Some(edited.clone()));
    assert_eq!(open(&reader_state, 1250000000000000011, &wire), None);

    // Files and stickers survive an edit, and a caption can be removed.
    let file = attachment::File { name: "a.txt", mime: "text/plain", data: b"x", spoiler: false };
    let (descriptor, blobs) = attachment::seal(channel, user, "caption", &[file]).unwrap();
    let with_file = account.seal_body(channel, &descriptor, &[]).unwrap();
    let original_file = row("1250000000000000011", user, &with_file, 1);
    // Its editor holds the caption alone, not the files' placeholders.
    assert_eq!(open(&account.state, 1250000000000000011, &with_file).as_deref(), Some("caption"));
    for text in ["new caption", ""] {
        let wire = account.seal_edit(channel, &original_file, text, dm).unwrap();
        let content = attachment::parse(&read(&wire).1).unwrap();
        assert_eq!(content.text, text);
        assert!(content.bundle.unwrap().open(channel, user, &blobs).is_ok());
    }
    let payload: serde_json::Value = serde_json::from_str(&descriptor[6..]).unwrap();
    let stickers = json!([["100000000000000003", "wave", 1]]);
    let rich = account
        .seal_body(channel, &format!("PCER2:{}", json!(["hi", null, stickers])), &[])
        .unwrap();
    let wire = account
        .seal_edit(channel, &row("1250000000000000012", user, &rich, 0), "", dm)
        .unwrap();
    assert_eq!(read(&wire).1, format!("PCER2:{}", json!(["", null, stickers])));
    assert_eq!(open(&account.state, 1250000000000000012, &rich).as_deref(), Some("hi"));
    assert_eq!(open(&account.state, 1250000000000000012, &wire).as_deref(), Some(""));

    // A text that does not fit in an envelope says so, spends no counter and
    // goes as the bundle's file. Its edit is one or the other.
    let long = "long \u{1f512} ".repeat(300);
    let counter = account.state.send_counter;
    assert_eq!(account.seal_text(channel, &long).err(), Some(crate::TOO_LONG));
    assert_eq!(account.seal_edit(channel, &original, &long, dm).err(), Some(crate::TOO_LONG));
    let nearly = "x".repeat(1900);
    assert_eq!(account.seal_text(channel, &nearly).err(), Some(crate::TOO_LONG), "its envelope is what is too long");
    assert_eq!(account.state.send_counter, counter);
    let (bundle, files) = attachment::seal_detached(channel, user, &long, &[]).unwrap();
    let sent_long = account.seal_body(channel, &bundle, &[]).unwrap();
    let original_long = row("1250000000000000018", user, &sent_long, 1);
    let opened = |wire: &str, blobs: &[Vec<u8>]| {
        let content = attachment::parse(&read(wire).1).unwrap();
        assert_eq!(content.detached, Some(0));
        let files = content.bundle.unwrap().open(channel, user, blobs).unwrap();
        String::from_utf8(files[0].data.to_vec()).unwrap()
    };
    assert_eq!(opened(&sent_long, &files), long);
    // Its editor's text is not in the envelope: it is looked up by the bundle.
    assert_eq!(open(&account.state, 1250000000000000018, &sent_long), None);
    let editable = crate::editable_content(&account.state, user, channel, 1250000000000000018, &sent_long).unwrap();
    assert_eq!(editable.bundle.unwrap().root_hash(), attachment::parse(&bundle).unwrap().bundle.unwrap().root_hash());
    // Keeping its file, it cannot be changed; sealed whole, it can.
    assert_eq!(account.seal_edit(channel, &original_long, "short", dm).err(), Some(crate::LONG_TEXT));
    let short = account.reseal_edit(channel, &original_long, "short", "short", dm).unwrap();
    assert_eq!(read(&short).1, "short");
    assert!(read(&short).0.counter() > read(&sent_long).0.counter());
    let (again, blobs) = attachment::seal_detached(channel, user, &nearly, &[]).unwrap();
    for before in [&original, &original_long] {
        let wire = account.reseal_edit(channel, before, &nearly, &again, dm).unwrap();
        assert_eq!(opened(&wire, &blobs), nearly);
    }
    // The files of a message with files are not given up for it, and a
    // message is not emptied.
    let file = attachment::File { name: "a.txt", mime: "text/plain", data: b"x", spoiler: false };
    let (beside, _) = attachment::seal_detached(channel, user, &long, &[file]).unwrap();
    let beside = row("1250000000000000019", user, &account.seal_body(channel, &beside, &[]).unwrap(), 2);
    let counter = account.state.send_counter;
    for (before, text) in [(&original_file, "text"), (&beside, "text"), (&original_long, ""), (&original, "")] {
        assert!(account.reseal_edit(channel, before, text, &again, dm).is_err(), "{text}");
    }
    assert_eq!(account.state.send_counter, counter);
    // Sealed again with its files, it takes a longer text and a shorter one.
    assert!(crate::editable_content(&account.state, user, channel, 1250000000000000019, &beside.content).is_some());
    assert_eq!(account.seal_edit(channel, &beside, "short", dm).err(), Some(crate::LONG_TEXT));
    let (longer, longer_blobs) = attachment::seal_detached(channel, user, &long, &[file]).unwrap();
    let (shorter, shorter_blobs) = attachment::seal(channel, user, "short", &[file]).unwrap();
    for before in [&original_file, &beside] {
        for (body, blobs, text) in [(&longer, &longer_blobs, ""), (&shorter, &shorter_blobs, "short")] {
            let wire = account.reseal_edit(channel, before, "new text", body, dm).unwrap();
            let content = attachment::parse(&read(&wire).1).unwrap();
            assert_eq!(content.text, text);
            assert_eq!(content.bundle.unwrap().open(channel, user, blobs).unwrap()[0].name, "a.txt");
        }
    }

    // Refused edits spend no counter.
    let counter = account.state.send_counter;
    let detached = account
        .seal_body(channel, &format!("PCET1:{}", json!([payload[1], 0])), &[])
        .unwrap();
    let mobile = pcem::encrypt(
        &account.state.identity, user, channel, std::slice::from_ref(&bob_public), "from mobile", &[], now, 1 << 52,
    )
    .unwrap();
    let from_bob = pcem::encrypt(&bob, peer, channel, std::slice::from_ref(&alice), "hi alice", &[], now, 1).unwrap();
    let mut tampered = original.clone();
    tampered.content.push('!');
    let mut elsewhere = original.clone();
    elsewhere.channel_id = Some(user.into());
    let counter = counter + 1; // the detached message above
    // A second desktop using the same identity may have reached our next
    // counter already. A refused edit must not make a retry succeed.
    let ahead = pcem::encrypt(
        &account.state.identity, user, channel, std::slice::from_ref(&bob_public), "other desktop", &[], now, counter + 1,
    )
    .unwrap();
    let other = row("1250000000000000017", user, &ahead, 0);
    for _ in 0..2 {
        assert_eq!(
            account.seal_edit(channel, &other, "replacement", dm).err(),
            Some("This message was sent with a newer counter, so it cannot be edited here")
        );
        assert_eq!(account.state.send_counter, counter);
    }
    // The editor is not offered the text of a message whose edit is refused.
    for (id, unopened) in [
        (1250000000000000013, &detached),
        (1250000000000000014, &mobile),
        (1250000000000000017, &ahead),
        (1250000000000000015, &from_bob),
        (1250000000000000016, &"plain text".to_owned()),
        (1250000000000000010, &tampered.content),
    ] {
        assert_eq!(open(&account.state, id, unopened), None, "{id}");
    }
    assert_eq!(crate::editable_text(&account.state, user, user, 1250000000000000010, &sent), None);
    for (refused, text) in [
        (original.clone(), ""),
        (original.clone(), "x".repeat(2001).as_str()),
        (row("1250000000000000010", user, &sent, 1), "files appeared"),
        (row("1250000000000000011", user, &with_file, 0), "files vanished"),
        (row("1250000000000000013", user, &detached, 1), "detached"),
        (row("1250000000000000014", user, &mobile, 0), "mobile"),
        (row("1250000000000000015", peer, &from_bob, 0), "not mine"),
        (row("1250000000000000015", user, &from_bob, 0), "forged author"),
        (row("1250000000000000016", user, "plain text", 0), "never encrypted"),
        (tampered, "tampered"),
        (elsewhere, "another channel"),
    ] {
        assert!(account.seal_edit(channel, &refused, text, dm).is_err(), "{text}");
        assert_eq!(account.state.send_counter, counter, "{text}");
    }
    // Someone selected since then can be sent new messages, but an edit
    // must not hand them the original's attachment keys.
    let third = "1100000000000000099";
    let extra = pcem::Identity::generate(now).unwrap().public(third).unwrap();
    let fp = extra.fingerprint.clone();
    account.state.observe_announcement(extra, now, now, now);
    account.state.verify(third, &fp).unwrap();
    let mut group = Snapshot { kind: Kind::GroupDm, participant_user_ids: vec![peer.into(), third.into()] };
    group.participant_user_ids.sort();
    let pending = Destination {
        user: account.user,
        channel: channel.parse().unwrap(),
        chat: account.state.conversations[channel].clone(),
    };
    account.state.configure(channel, group.clone(), &group.participant_user_ids).unwrap();
    assert!(pending.check(&account).is_err());
    assert_eq!(account.state.channel_status(channel), ChannelStatus::On);
    for old in [&original, &original_file] {
        let refused = account.seal_edit(channel, old, "private", || Ok(group.clone())).err();
        assert!(refused.unwrap().starts_with("Not everyone here could read this message before."));
        assert_eq!(account.state.send_counter, counter);
    }
    // Leaving someone out since is no reason to refuse.
    let to_both = account.seal_text(channel, "to both").unwrap();
    account.state.configure(channel, group.clone(), &snapshot.participant_user_ids).unwrap();
    let wire = account
        .seal_edit(channel, &row("1250000000000000013", user, &to_both, 0), "to one", || Ok(group.clone()))
        .unwrap();
    assert_eq!(read(&wire).0.recipient_ids().collect::<Vec<_>>(), [peer]);
    let counter = account.state.send_counter;
    account.state.configure(channel, snapshot.clone(), &snapshot.participant_user_ids).unwrap();
    // An edit in a group needs to know who is in it, as a send does.
    account.state.conversations.get_mut(channel).unwrap().snapshot.kind = Kind::GroupDm;
    assert_eq!(
        account.seal_edit(channel, &original, "third", || Err("no authorized roster")).err(),
        Some("no authorized roster")
    );
    assert_eq!(account.state.send_counter, counter);
    // And nothing is sealed once the conversation stops being protected.
    account.state.conversations.get_mut(channel).unwrap().snapshot.kind = Kind::Dm;
    account.seal_edit(channel, &original, "third", dm).unwrap();
    account.state.conversations.get_mut(channel).unwrap().review_required = Some(Review::LocalIdentityChanged);
    assert!(account.seal_edit(channel, &original, "fourth", dm).is_err());
    assert_eq!(account.state.send_counter, counter + 1);
}

const CHANNEL: &str = "100000000000000001";
const SENDER: &str = "100000000000000002";

/// Same public synthetic inputs as Electron/mobile's attachments.test.ts. Use
/// independent ring primitives and literal reference encodings for the oracle.
fn reference() -> (Bundle, Vec<u8>) {
    use ring::{aead, hkdf};
    struct Len;
    impl hkdf::KeyType for Len {
        fn len(&self) -> usize {
            44
        }
    }
    let salt: [u8; 16] = std::array::from_fn(|i| i as u8);
    let key: [u8; 32] = std::array::from_fn(|i| 16 + i as u8);
    let id = pcem::encode(salt);
    let digest_aad = br#"{"v":1,"c":"100000000000000001","s":"100000000000000002","b":"AAECAwQFBgcICQoLDA0ODw","i":0,"n":1}"#;
    let meta = br#"{"v":1,"n":"proof.png","m":"image/png","s":8,"p":false,"d":"encrypted proof","w":1,"h":1,"t":null,"q":null}"#;
    let info = [
        b"ProtonnCord/SecureMessaging/v1/attachment-kdf\0".as_slice(),
        digest_aad,
    ];
    let mut material = [0; 44];
    hkdf::Salt::new(hkdf::HKDF_SHA256, &salt)
        .extract(&key)
        .expand(&info, Len)
        .unwrap()
        .fill(&mut material)
        .unwrap();
    let cipher =
        aead::LessSafeKey::new(aead::UnboundKey::new(&aead::AES_256_GCM, &material[..32]).unwrap());
    let bytes = [0x89, 0x50, 0x4e, 0x47, 1, 2, 3, 4];
    let mut blob = [
        (meta.len() as u32).to_be_bytes().as_slice(),
        meta.as_slice(),
        &bytes,
    ]
    .concat();
    cipher
        .seal_in_place_append_tag(
            aead::Nonce::try_assume_unique_for_key(&material[32..]).unwrap(),
            aead::Aad::from(digest_aad),
            &mut blob,
        )
        .unwrap();
    let digest = Sha256::digest(&blob);
    let root = Sha256::new()
        .chain_update(b"ProtonnCord/SecureMessaging/v1/attachment-root\0")
        .chain_update(salt)
        .chain_update(1u32.to_be_bytes())
        .chain_update(digest)
        .finalize();
    let descriptor = json!([
        "caption",
        [
            id,
            pcem::encode(key),
            1,
            pcem::encode(root),
            [[pcem::encode(digest), 1, 8, "proof.png"]]
        ]
    ]);
    (
        attachment::parse(&format!("PCEA3:{descriptor}"))
            .unwrap()
            .bundle
            .unwrap(),
        blob,
    )
}

fn row(bundle: &Bundle, i: usize, size: usize) -> RemoteFile {
    let filename = bundle.filename(i);
    let id = (100000000000000020u64 + i as u64).to_string();
    let url = format!(
        "https://cdn.discordapp.com/attachments/{CHANNEL}/{id}/{filename}?signed=synthetic"
    );
    RemoteFile {
        id,
        filename,
        url,
        size,
    }
}

#[test]
fn synthetic_download_authenticates_the_original_format_and_fails_closed() {
    let (bundle, blob) = reference();
    let rows = [row(&bundle, 0, blob.len())];
    let channel = CHANNEL.parse().unwrap();
    let open = |data: Vec<u8>| {
        download_files(
            &bundle,
            &rows,
            channel,
            SENDER,
            || true,
            |_, _, _| Ok(data.clone()),
        )
    };
    let opened = open(blob.clone()).unwrap();
    assert!(
        opened.len() == 1
            && opened[0].name == "proof.png"
            && opened[0].data.as_slice() == [0x89, 0x50, 0x4e, 0x47, 1, 2, 3, 4]
    );
    assert!(open(blob[1..].to_vec()).is_err());
    let mut altered = blob.clone();
    altered[0] ^= 1;
    assert!(open(altered).is_err());
    let active = Cell::new(true);
    assert!(
        download_files(
            &bundle,
            &rows,
            channel,
            SENDER,
            || active.get(),
            |_, _, _| {
                active.set(false);
                Ok(blob.clone())
            }
        )
        .is_err()
    );
    let mut invalid = rows[0].clone();
    invalid.url = invalid.url.replace("cdn.discordapp.com", "example.invalid");
    assert!(
        download_files(
            &bundle,
            &[invalid],
            channel,
            SENDER,
            || true,
            |_, _, _| panic!("invalid origin reached transport")
        )
        .is_err()
    );
    let mut invalid = rows[0].clone();
    invalid.size = attachment::LIMIT + 1;
    assert!(
        download_files(
            &bundle,
            &[invalid],
            channel,
            SENDER,
            || true,
            |_, _, _| panic!("oversize reached transport")
        )
        .is_err()
    );
    assert!(
        download_files(
            &bundle,
            &rows,
            channel,
            SENDER,
            || false,
            |_, _, _| panic!("cancelled request reached transport")
        )
        .is_err()
    );
}

#[test]
fn reversed_attachment_records_are_ordered_by_opaque_filename() {
    let file = attachment::File {
        name: "a",
        mime: "text/plain",
        data: b"x",
        spoiler: false,
    };
    let (secret, blobs) = attachment::seal(
        CHANNEL,
        SENDER,
        "",
        &[
            file,
            attachment::File {
                name: "b",
                mime: "text/plain",
                data: b"y",
                spoiler: true,
            },
        ],
    )
    .unwrap();
    let b = attachment::parse(&secret).unwrap().bundle.unwrap();
    let mut rows = [row(&b, 1, blobs[1].len()), row(&b, 0, blobs[0].len())];
    let opened = download_files(
        &b,
        &rows,
        CHANNEL.parse().unwrap(),
        SENDER,
        || true,
        |id, _, _| Ok(blobs[(id - 100000000000000020) as usize].clone()),
    )
    .unwrap();
    assert!(opened[0].data.as_slice() == b"x" && opened[1].data.as_slice() == b"y");
    rows[0] = rows[1].clone();
    assert!(
        download_files(
            &b,
            &rows,
            CHANNEL.parse().unwrap(),
            SENDER,
            || true,
            |_, _, _| panic!("duplicate reached transport")
        )
        .is_err()
    );
}

#[test]
fn verified_history_never_rebinds_a_known_record_or_rolls_back_an_edit() {
    let fixture: serde_json::Value = serde_json::from_str(include_str!(
        "../../../../secure-messaging-pcem/tests/fixtures/ts-vectors.json"
    ))
    .unwrap();
    let author = fixture["aliceId"].as_str().unwrap();
    let local = fixture["bobId"].as_str().unwrap();
    let channel = fixture["channel"].as_str().unwrap();
    let mut state = State::new(serde_json::from_value(fixture["bob"].clone()).unwrap());
    let snapshot = Snapshot {
        kind: Kind::Dm,
        participant_user_ids: vec![author.to_owned()],
    };
    state
        .configure(channel, snapshot.clone(), &snapshot.participant_user_ids)
        .unwrap();
    let (peer, time) =
        pcem::verify_announcement(fixture["announcement"].as_str().unwrap(), author).unwrap();
    let fingerprint = peer.fingerprint.clone();
    state.observe_announcement(peer, time, time, pcem::now());
    state.verify(author, &fingerprint).unwrap();
    let record = |id: &str, v: usize, edited: Option<&str>| DiscordMessage {
        id: id.to_owned(),
        channel_id: Some(channel.into()),
        author: DiscordAuthor { id: author.into() },
        content: fixture["messages"][v].as_str().unwrap().into(),
        attachments: vec![],
        edited_timestamp: edited.map(str::to_owned),
    };
    let id = "1250000000000000009";
    let original = record(id, 0, None);
    let edit = record(id, 2, Some("2026-11-01T12:00:00Z"));
    let copy = record("1250000000000000010", 0, None);
    let mut run = |rows| {
        accept_history(
            &mut state,
            local,
            channel,
            &snapshot.participant_user_ids,
            rows,
        )
        .1
    };
    assert_eq!(run(vec![original.clone(), original.clone()]).len(), 1);
    assert!(run(vec![copy]).is_empty());
    assert_eq!(run(vec![edit.clone()]).len(), 1);
    assert!(run(vec![original.clone()]).is_empty());
    assert!(run(vec![edit.clone(), original]).is_empty());
    let mut wrong = edit.clone();
    wrong.channel_id = Some(local.into());
    assert!(run(vec![wrong]).is_empty());
    let mut wrong = edit.clone();
    wrong.author.id = local.into();
    assert!(run(vec![wrong]).is_empty());
    assert_eq!(run(vec![edit.clone()]).len(), 1);

    // A replacement plugin starts with persisted trust and replay state and
    // an empty display cache. Revalidate fresh rows against that state.
    let snapshot_bytes = serde_json::to_vec(&state).unwrap();
    let mut restored: State = serde_json::from_slice(&snapshot_bytes).unwrap();
    let mut tampered = edit.clone();
    tampered.content.push('!');
    let mut revalidate = |rows| {
        accept_history(&mut restored, local, channel, &snapshot.participant_user_ids, rows)
    };
    for invalid in [record(id, 0, None), record("1250000000000000010", 2, None), tampered] {
        let (changed, accepted) = revalidate(vec![invalid]);
        assert!(!changed && accepted.is_empty());
    }
    let (changed, accepted) = revalidate(vec![edit.clone(), edit.clone()]);
    assert!(!changed && accepted == std::slice::from_ref(&edit));
    assert_eq!(restored.send_counter, state.send_counter);

    // Rendering uses the same saved decisions even without a server edit
    // timestamp in the native row. Only the current edit may show plaintext.
    let project = |row: DiscordMessage| {
        crate::open_row(&restored, local, channel.parse().unwrap(), author,
            row.id.parse().unwrap(), &row.content)
    };
    assert!(matches!(project(edit), Some(crate::Row::Opened(_))));
    assert!(matches!(project(record(id, 0, None)), Some(crate::Row::Misplaced)));
    assert!(matches!(project(record("1250000000000000010", 2, None)), Some(crate::Row::Misplaced)));
}
