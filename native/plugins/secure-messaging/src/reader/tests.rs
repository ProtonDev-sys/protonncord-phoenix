use super::*;
use serde_json::json;
use sha2::{Digest, Sha256};
use std::cell::Cell;

/// An operator supplies one account, one conversation and a ciphertext-only
/// history page. Exercise the same acceptance and display checks as the
/// history reader. All replay updates stay in the local State value.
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
    let mut selection = Some(Selection::Latest);
    for expected in &accepted {
        let (selected, navigation) = selection.take().expect("missing navigation")
            .resolve(Some(&accepted)).unwrap();
        assert!(selected == expected);
        selection = navigation.older;
    }
    assert!(selection.is_none(), "reader did not reach the end of verified history");
    let mut renderable = 0;
    let mut bundles = 0;
    let mut cards = 0;
    let file_map: std::collections::HashMap<u64, PathBuf> = match std::env::var_os("PCEM_CHECK_FILES") {
        Some(path) => serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap(),
        None => Default::default(),
    };
    let mut opened_files = 0;
    let mut inline_image_previews = 0;
    for row in &accepted {
        let record = row.incoming(&channel).unwrap();
        let envelope = pcem::Envelope::parse(&row.content, &channel, &row.author.id).unwrap();
        assert!(state.current_record(&record, &envelope));
        let plain = Zeroizing::new(state.open_message(&account, &record, &envelope).unwrap());
        if let Ok(content) = attachment::parse(&plain) {
            renderable += 1;
            bundles += usize::from(content.bundle.is_some());
            cards += link_cards(&content.text).len();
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
                inline_image_previews += opened.iter()
                    .filter(|file| !file.spoiler && preview::picture(file).is_some())
                    .count();
            }
        }
    }
    println!("sampled={sampled} verified={} renderable={renderable} bundles={bundles} local_cards={cards} opened_files={opened_files} reader_image_previews={inline_image_previews}", accepted.len());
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
    let mut account = Account {
        user: user.parse().unwrap(),
        vault,
        state: State::new(serde_json::from_value(fixture["alice"].clone()).unwrap()),
        keys: Default::default(),
        write_failed: false,
        revision: 0,
        history: None,
        pending_history: HistoryRequests::default(),
        legacy_status: LegacyVaultStatus::NotFound,
    };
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
        account.history = Some((channel.parse().unwrap(), Vec::new()));
        let wire = account.seal_composer_text(channel, caption, || {
            panic!("a verified direct message requested group membership")
        }).unwrap();
        assert!(account.history.is_none(), "saved state invalidates verified history");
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
    drop(account);
    let (vault, stored) = Vault::open(temp.path(), user, crate::vault::Windows::Direct).unwrap();
    let state = stored.unwrap();
    assert_eq!(state.send_counter, 2);
    let mut account = Account {
        user: user.parse().unwrap(),
        vault,
        state,
        keys: Default::default(),
        write_failed: false,
        revision: 0,
        history: None,
        pending_history: HistoryRequests::default(),
        legacy_status: LegacyVaultStatus::NotFound,
    };
    let path = temp.path().join("pcem").join(user).join("state.bin");
    std::fs::rename(&path, path.with_extension("bak")).unwrap();
    std::fs::create_dir(&path).unwrap();
    account.history = Some((channel.parse().unwrap(), Vec::new()));
    assert!(account.seal_text(channel, caption).is_err());
    assert!(account.history.is_none(), "failed save invalidates verified history");
    assert!(account.write_failed && account.seal_text(channel, caption).is_err());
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
    let mut account = Account {
        user: user.parse().unwrap(),
        vault: Vault::open(temp.path(), user, crate::vault::Windows::Direct).unwrap().0,
        state: State::new(serde_json::from_value(fixture["alice"].clone()).unwrap()),
        keys: Default::default(),
        write_failed: false,
        revision: 0,
        history: None,
        pending_history: HistoryRequests::default(),
        legacy_status: LegacyVaultStatus::NotFound,
    };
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
    let (wire, shown) = account.seal_edit(channel, &original, &edited, dm).unwrap();
    let (envelope, plain) = read(&wire);
    assert_eq!(attachment::parse(&plain).unwrap().text, edited);
    assert_eq!(shown.as_deref().map(String::as_str), Some(edited.as_str()));
    assert!(envelope.counter() > read(&sent).0.counter() && !wire.contains("second"));
    assert_eq!(envelope.mentions(), [peer.to_owned()]);
    // The editor opens with what was written, before and after the edit.
    let open = |state: &State, id: u64, wire: &str| crate::editable_text(state, user, channel, id, wire);
    assert_eq!(open(&account.state, 1250000000000000010, &sent).as_deref(), Some("first"));
    assert_eq!(open(&account.state, 1250000000000000010, &wire), Some(edited.clone()));
    // The reader that accepted the original accepts the edit and never goes back.
    let mut after = row("1250000000000000010", user, &wire, 0);
    after.edited_timestamp = Some("2099-01-01T00:00:00Z".into());
    let mut reader_state = account.state.clone();
    let mut accept = |rows| accept_history(&mut reader_state, user, channel, &snapshot.participant_user_ids, rows).1;
    assert_eq!(accept(vec![original.clone()]).len(), 1);
    assert_eq!(accept(vec![after]).len(), 1);
    assert!(accept(vec![original.clone()]).is_empty());

    // Files and stickers survive an edit, and a caption can be removed.
    let file = attachment::File { name: "a.txt", mime: "text/plain", data: b"x", spoiler: false };
    let (descriptor, blobs) = attachment::seal(channel, user, "caption", &[file]).unwrap();
    let with_file = account.seal_body(channel, &descriptor, &[]).unwrap();
    let original_file = row("1250000000000000011", user, &with_file, 1);
    // Its editor holds the caption alone, not the files' placeholders.
    assert_eq!(open(&account.state, 1250000000000000011, &with_file).as_deref(), Some("caption"));
    for text in ["new caption", ""] {
        let (wire, _) = account.seal_edit(channel, &original_file, text, dm).unwrap();
        let content = attachment::parse(&read(&wire).1).unwrap();
        assert_eq!(content.text, text);
        assert!(content.bundle.unwrap().open(channel, user, &blobs).is_ok());
    }
    let payload: serde_json::Value = serde_json::from_str(&descriptor[6..]).unwrap();
    let stickers = json!([["100000000000000003", "wave", 1]]);
    let rich = account
        .seal_body(channel, &format!("PCER2:{}", json!(["hi", null, stickers])), &[])
        .unwrap();
    let (wire, shown) = account
        .seal_edit(channel, &row("1250000000000000012", user, &rich, 0), "", dm)
        .unwrap();
    assert_eq!(read(&wire).1, format!("PCER2:{}", json!(["", null, stickers])));
    assert_eq!(shown.as_deref().map(String::as_str), Some("Sticker · wave"));
    assert_eq!(open(&account.state, 1250000000000000012, &rich).as_deref(), Some("hi"));
    assert_eq!(open(&account.state, 1250000000000000012, &wire).as_deref(), Some(""));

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
    // The editor is not offered the text of a message whose edit is refused.
    for (id, unopened) in [
        (1250000000000000013, &detached),
        (1250000000000000014, &mobile),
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
    // A group whose membership changed needs review before an edit, as a send does.
    account.state.conversations.get_mut(channel).unwrap().snapshot.kind = Kind::GroupDm;
    assert_eq!(
        account.seal_edit(channel, &original, "third", || Err("no authorized roster")).err(),
        Some("no authorized roster")
    );
    assert_eq!(account.state.send_counter, counter);
    // And nothing is sealed once the conversation stops being protected.
    account.state.conversations.get_mut(channel).unwrap().snapshot.kind = Kind::Dm;
    account.seal_edit(channel, &original, "third", dm).unwrap();
    account.state.conversations.get_mut(channel).unwrap().review_required = Some(Review::ParticipantChanged);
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
fn local_cards_suppress_code_angle_links_and_credentials() {
    let text = "**[Docs](https://example.invalid/help)** \x60https://code.invalid\x60 <https://hidden.invalid> https://u:p@private.invalid https://example.invalid/help";
    assert_eq!(
        link_cards(text),
        ["example.invalid\nhttps://example.invalid/help"]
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

    let temp = tempfile::tempdir().unwrap();
    let numeric = channel.parse().unwrap();
    let mut account = Account {
        user: local.parse().unwrap(),
        vault: Vault::open(temp.path(), local, crate::vault::Windows::Direct).unwrap().0,
        state: restored,
        keys: Default::default(),
        write_failed: false,
        revision: 1,
        history: Some((numeric, accepted)),
        pending_history: HistoryRequests::default(),
        legacy_status: LegacyVaultStatus::NotFound,
    };
    let pinned = Selection::Exact(id.into());
    let page = HistoryPage::open(&account, numeric, channel, local, &pinned).unwrap();
    assert!(page.record.as_ref().unwrap().content.is_some());
    assert!(page.current(account.revision, history_rows(&account, numeric)));
    // Even a stale cache cannot render an envelope superseded in the replay state.
    account.history = Some((numeric, vec![record(id, 0, None)]));
    assert!(!page.current(account.revision, history_rows(&account, numeric)));
    assert!(HistoryPage::open(&account, numeric, channel, local, &pinned).is_err());
}

// The poll publishes verified rows in descending snowflake order. These
// fixtures exercise the viewer after that handoff, including cache-only changes.
fn cached_message(id: &str) -> DiscordMessage {
    DiscordMessage {
        id: id.into(),
        channel_id: Some(CHANNEL.into()),
        author: DiscordAuthor { id: SENDER.into() },
        content: "original".into(),
        edited_timestamp: None,
        attachments: vec![],
    }
}

fn displayed(selection: Selection, rows: &[DiscordMessage]) -> HistoryPage {
    let record = selection
        .resolve(Some(rows))
        .map(|(row, nav)| DisplayedRecord {
            row: row.clone(),
            nav,
            content: None,
        });
    HistoryPage {
        selection,
        record,
        revision: 4,
    }
}

#[test]
fn latest_tracks_insertions_and_deletions_even_without_a_revision_change() {
    let mut rows = vec![cached_message("20")];
    let first = displayed(Selection::Latest, &rows);
    assert!(first.current(4, Some(&rows)));
    rows.insert(0, cached_message("30"));
    assert!(!first.current(4, Some(&rows)));
    let newest = displayed(Selection::Latest, &rows);
    assert_eq!(newest.record.as_ref().unwrap().row.id, "30");
    rows.remove(0);
    assert!(!newest.current(4, Some(&rows)));
    assert_eq!(Selection::Latest.resolve(Some(&rows)).unwrap().0.id, "20");
    rows.clear();
    let empty = displayed(Selection::Latest, &rows);
    assert!(empty.record.is_err() && empty.current(4, Some(&rows)));
    rows.push(cached_message("40"));
    assert!(!empty.current(4, Some(&rows)));
}

#[test]
fn pinned_edit_invalidates_files_and_deletion_never_selects_a_neighbor() {
    let mut rows = vec![cached_message("30"), cached_message("20")];
    let selection = Selection::Exact("20".into());
    let page = displayed(selection.clone(), &rows);
    let nav = &page.record.as_ref().unwrap().nav;
    assert_eq!((nav.number, nav.total), (1, 1));
    assert!(nav.newer.is_none() && nav.older.is_none());
    assert!(!page.current(5, Some(&rows)));
    assert!(!page.current(4, None));
    rows[1].content = "edited".into();
    rows[1].edited_timestamp = Some("2026-11-01T12:00:00Z".into());
    assert!(!page.current(4, Some(&rows)));
    let edited = displayed(selection.clone(), &rows);
    assert_eq!(edited.record.as_ref().unwrap().row.content, "edited");
    rows.pop();
    assert!(!edited.current(4, Some(&rows)));
    let missing = displayed(selection, &rows);
    assert!(missing.record.is_err());
    rows.push(cached_message("10"));
    assert!(missing.current(4, Some(&rows)));
}

#[test]
fn ordinary_navigation_keeps_the_selected_id_and_can_return_to_live_latest() {
    let mut rows = vec![
        cached_message("30"),
        cached_message("20"),
        cached_message("10"),
    ];
    let nav = Selection::Latest.resolve(Some(&rows)).unwrap().1;
    assert!(nav.newer.is_none());
    let older = nav.older.unwrap();
    let page = displayed(older.clone(), &rows);
    rows.insert(0, cached_message("40"));
    assert!(!page.current(4, Some(&rows)));
    let (row, nav) = older.resolve(Some(&rows)).unwrap();
    assert_eq!((row.id.as_str(), nav.number, nav.total), ("20", 3, 4));
    let oldest = nav.older.unwrap();
    assert!(oldest.resolve(Some(&rows)).unwrap().1.older.is_none());
    let newer = nav.newer.unwrap();
    let (row, nav) = newer.resolve(Some(&rows)).unwrap();
    assert_eq!(row.id, "30");
    assert_eq!(nav.newer, Some(Selection::Latest));
    rows.remove(2);
    assert!(older.resolve(Some(&rows)).is_err());
}

#[test]
fn cancellation_and_binding_loss_cannot_revive_a_discarded_view() {
    let mut session = Session {
        user: 1,
        channel: 2,
        target: None,
        cancelled: false,
    };
    assert!(!session.active_for(9, 2) && !session.active_for(1, 9));
    let revision = Cell::new(4);
    let active = while_valid(|| session.active_for(1, 2) && revision.get() == 4);
    assert!(active());
    revision.set(5);
    assert!(!active());
    revision.set(4);
    assert!(!active());
    drop(active);
    session.cancelled = true;
    assert!(!session.active_for(1, 2));
}
