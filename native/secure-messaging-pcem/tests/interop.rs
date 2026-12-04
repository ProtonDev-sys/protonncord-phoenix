use protonncord_pcem as pcem;
use serde::Deserialize;

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Vectors {
    channel: String,
    alice_id: String,
    bob_id: String,
    time: u64,
    plaintext: String,
    alice: pcem::Identity,
    bob: pcem::Identity,
    pub_alice: pcem::PublicIdentity,
    pub_bob: pcem::PublicIdentity,
    profile_input: String,
    binding: String,
    root_fingerprint: String,
    vault_key: String,
    one_key: String,
    formatted: String,
    announcement: String,
    messages: Vec<String>,
}

fn vectors() -> Vectors {
    serde_json::from_str(include_str!("fixtures/ts-vectors.json")).unwrap()
}

#[test]
fn typescript_announcements_are_byte_identical() {
    let v = vectors();
    let (alice, created) = pcem::verify_announcement(&v.announcement, &v.alice_id).unwrap();
    assert_eq!(alice, v.pub_alice);
    assert_eq!(created, v.time);
    assert_eq!(
        pcem::display_fingerprint(&alice.fingerprint).unwrap(),
        v.formatted
    );
    assert_eq!(
        pcem::announce(&v.alice, &v.alice_id).unwrap(),
        v.announcement
    );
    assert!(pcem::verify_announcement(&v.announcement, &v.bob_id).is_err());
    let reordered = v
        .announcement
        .replace(r#""v":1,"t":"k""#, r#""t":"k","v":1"#);
    assert!(pcem::verify_announcement(&reordered, &v.alice_id).is_err());
}

#[test]
fn decrypt_typescript_pcem1_pcem2_and_pcem3() {
    let v = vectors();
    for (index, wire) in v.messages.iter().enumerate() {
        let envelope = pcem::Envelope::parse(wire, &v.channel, &v.alice_id).unwrap();
        assert!(pcem::is_wire(wire));
        assert_eq!(envelope.counter(), index as u64 + 1);
        assert_eq!(envelope.timestamp(), v.time);
        if index == 2 {
            assert_eq!(envelope.mentions(), [v.bob_id.as_str()]);
        } else {
            assert!(envelope.mentions().is_empty());
        }
        assert_eq!(
            envelope.decrypt(&v.bob, &v.bob_id, &v.pub_alice).unwrap(),
            v.plaintext
        );
        assert_eq!(
            envelope
                .decrypt(&v.alice, &v.alice_id, &v.pub_alice)
                .unwrap(),
            v.plaintext
        );
        assert!(
            pcem::Envelope::parse(wire, &v.bob_id, &v.alice_id)
                .and_then(|envelope| envelope.decrypt(&v.bob, &v.bob_id, &v.pub_alice))
                .is_err()
        );
        assert!(
            pcem::Envelope::parse(wire, &v.channel, &v.bob_id)
                .and_then(|envelope| envelope.decrypt(&v.bob, &v.bob_id, &v.pub_alice))
                .is_err()
        );
        assert!(!pcem::is_wire(&format!("{wire} ")));
        assert!(!pcem::is_wire(&wire.replacen(',', ", ", 1)));
    }
    let tampered =
        v.messages[2].replace(&format!("<@{}>", v.bob_id), &format!("<@{}>", v.alice_id));
    let tampered = pcem::Envelope::parse(&tampered, &v.channel, &v.alice_id).unwrap();
    assert_eq!(
        tampered.decrypt(&v.bob, &v.bob_id, &v.pub_alice),
        Err(pcem::Error::Authentication)
    );
}

#[test]
fn onekey_identity_agrees_with_the_old_client() {
    let v = vectors();
    let secret = pcem::decode_fixed(&v.one_key).unwrap();
    let (binding, root, vault_key) = pcem::onekey_vault_key(&secret);
    assert_eq!(pcem::encode(pcem::onekey_profile_input()), v.profile_input);
    assert_eq!(binding, v.binding);
    assert_eq!(root, v.root_fingerprint);
    assert_eq!(pcem::encode(*vault_key), v.vault_key);
    let alice = pcem::Identity::from_onekey(&vault_key, &v.alice_id, v.time).unwrap();
    assert_eq!(alice.public(&v.alice_id).unwrap(), v.pub_alice);
    assert_eq!(
        serde_json::to_value(alice).unwrap(),
        serde_json::to_value(v.alice).unwrap()
    );
    assert_eq!(
        pcem::Identity::from_onekey(&[0x42; 32], &v.bob_id, v.time)
            .unwrap()
            .public(&v.bob_id)
            .unwrap(),
        v.pub_bob
    );
}

#[test]
fn rust_issues_pcem3_and_refuses_oversized_text() {
    let v = vectors();
    let peers = [v.pub_bob];
    let mentioned = [v.bob_id.clone()];
    let wire = pcem::encrypt(
        &v.alice,
        &v.alice_id,
        &v.channel,
        &peers,
        &v.plaintext,
        &mentioned,
        v.time,
        4,
    )
    .unwrap();
    let announcement = pcem::announce(&v.alice, &v.alice_id).unwrap();
    let envelope = pcem::Envelope::parse(&wire, &v.channel, &v.alice_id).unwrap();
    assert_eq!(
        envelope.decrypt(&v.bob, &v.bob_id, &v.pub_alice).unwrap(),
        v.plaintext
    );
    assert_eq!(envelope.mentions(), [v.bob_id.as_str()]);
    assert_eq!(
        pcem::encrypt(
            &v.alice,
            &v.alice_id,
            &v.channel,
            &peers,
            &"a".repeat(2000),
            &[],
            v.time,
            5
        ),
        Err(pcem::Error::TooLong)
    );

    if let Some(path) = std::env::var_os("PCEM_RUST_VECTOR") {
        let output = serde_json::json!({ "announcement": announcement, "message": wire });
        std::fs::write(path, serde_json::to_string_pretty(&output).unwrap() + "\n").unwrap();
    }
}

#[test]
fn checked_in_rust_vector_matches_the_typescript_verification_run() {
    let v = vectors();
    let output: serde_json::Value =
        serde_json::from_str(include_str!("fixtures/rust-vector.json")).unwrap();
    assert_eq!(
        output["announcement"].as_str(),
        Some(v.announcement.as_str())
    );
    let message =
        pcem::Envelope::parse(output["message"].as_str().unwrap(), &v.channel, &v.alice_id)
            .unwrap();
    assert_eq!(message.counter(), 4);
    assert_eq!(message.mentions(), [v.bob_id.as_str()]);
    assert_eq!(
        message.decrypt(&v.bob, &v.bob_id, &v.pub_alice).unwrap(),
        v.plaintext
    );
}
