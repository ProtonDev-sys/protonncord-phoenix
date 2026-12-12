use protonncord_pcem::{
    attachment::{self, File},
    encode,
};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

const CHANNEL: &str = "100000000000000001";
const AUTHOR: &str = "100000000000000002";

#[test]
fn opening_in_place_preserves_short_and_overlapping_payloads() {
    let data: Vec<u8> = (0..=255).cycle().take(128 * 1024 + 7).collect();
    let files = [1, 16, 129, data.len()].map(|size| File {
        name: "sample.bin",
        mime: "application/octet-stream",
        data: &data[..size],
        spoiler: false,
    });
    let (body, blobs) = attachment::seal(CHANNEL, AUTHOR, "", &files).unwrap();
    let bundle = attachment::parse(&body).unwrap().bundle.unwrap();
    let opened = bundle.open(CHANNEL, AUTHOR, &blobs).unwrap();
    assert_eq!(opened.len(), files.len());
    for (file, original) in opened.iter().zip(files) {
        assert_eq!(file.data.as_slice(), original.data);
    }
}

#[test]
fn complete_bundles_commit_to_order_context_and_metadata() {
    let files = [
        File {
            name: "proof.png",
            mime: "image/png",
            data: b"synthetic payload",
            spoiler: false,
        },
        File {
            name: "example.txt",
            mime: "text/plain",
            data: b"second example",
            spoiler: true,
        },
    ];
    let (secret, mut blobs) = attachment::seal(CHANNEL, AUTHOR, "**caption**", &files).unwrap();
    let content = attachment::parse(&secret).unwrap();
    assert_eq!(content.text, "**caption**");
    let bundle = content.bundle.unwrap();
    let opened = bundle.open(CHANNEL, AUTHOR, &blobs).unwrap();
    for (plain, input) in opened.iter().zip(&files) {
        assert!(
            plain.name == input.name
                && plain.mime == input.mime
                && plain.spoiler == input.spoiler
                && &**plain.data == input.data
        );
        for needle in [input.name.as_bytes(), input.mime.as_bytes(), input.data] {
            assert!(
                !blobs
                    .iter()
                    .any(|b| b.windows(needle.len()).any(|w| w == needle))
            );
        }
    }
    let (again, retry_blobs) = attachment::seal(CHANNEL, AUTHOR, "**caption**", &files).unwrap();
    assert!(*again != *secret);
    let retry = attachment::parse(&again).unwrap().bundle.unwrap();
    assert_ne!(bundle.filename(0), retry.filename(0));
    let mut mixed = blobs.clone();
    mixed[0] = retry_blobs[0].clone();
    assert!(bundle.open(CHANNEL, AUTHOR, &mixed).is_err());
    assert!(retry.open(CHANNEL, AUTHOR, &mixed).is_err());
    assert!(bundle.open(AUTHOR, CHANNEL, &blobs).is_err());
    assert!(bundle.open(CHANNEL, AUTHOR, &blobs[..1]).is_err());
    blobs.swap(0, 1);
    assert!(bundle.open(CHANNEL, AUTHOR, &blobs).is_err());
    blobs.swap(0, 1);

    let mut compact: Value = serde_json::from_str(&secret[6..]).unwrap();
    compact[1][1] = json!(encode([0; 32]));
    let wrong_key = attachment::parse(&format!("PCEA2:{compact}"))
        .unwrap()
        .bundle
        .unwrap();
    assert!(wrong_key.open(CHANNEL, AUTHOR, &blobs).is_err());
    blobs[1][0] ^= 1;
    assert!(bundle.open(CHANNEL, AUTHOR, &blobs).is_err());
}

#[test]
fn manifest_legacy_detached_and_reserved_content() {
    let file = File {
        name: "message.txt",
        mime: attachment::DETACHED_MIME,
        data: b"test",
        spoiler: true,
    };
    let (secret, blobs) = attachment::seal(CHANNEL, AUTHOR, "", &[file]).unwrap();
    let payload: Value = serde_json::from_str(&secret[6..]).unwrap();
    let mut desc = payload[1].clone();
    let digest = encode(Sha256::digest(&blobs[0]));
    desc.as_array_mut()
        .unwrap()
        .push(json!([[digest, 2, 4, "message.txt"]]));
    for (prefix, value) in [
        ("PCEA3", json!(["caption", desc])),
        (
            "PCER3",
            json!(["caption", desc, [["100000000000000003", "wave", 1]]]),
        ),
        ("PCET2", json!([desc, 0])),
        ("PCET1", json!([payload[1], 0])),
    ] {
        let parsed = attachment::parse(&format!("{prefix}:{value}")).unwrap();
        assert_eq!(parsed.detached, prefix.starts_with("PCET").then_some(0));
        assert!(parsed.bundle.unwrap().open(CHANNEL, AUTHOR, &blobs).is_ok());
    }
    let legacy = format!(
        r#"PCEA1:{{"v":1,"m":"","a":{{"i":{},"k":{},"c":1,"r":{}}}}}"#,
        desc[0], desc[1], desc[3]
    );
    assert!(
        attachment::parse(&legacy)
            .unwrap()
            .bundle
            .unwrap()
            .open(CHANNEL, AUTHOR, &blobs)
            .is_ok()
    );
    desc[4][0][2] = json!(3);
    let bad_meta = attachment::parse(&format!("PCEA3:{}", json!(["", desc]))).unwrap();
    assert!(
        bad_meta
            .bundle
            .unwrap()
            .open(CHANNEL, AUTHOR, &blobs)
            .is_err()
    );
    desc[4][0][0] = json!(encode([0; 32]));
    assert!(attachment::parse(&format!("PCEA3:{}", json!(["", desc]))).is_err());
    for text in ["PCEA2:hello", "PCET22:unknown", "PCER1:literal"] {
        assert!(attachment::parse(text).is_err());
        let escaped = attachment::parse(&attachment::escape_text(text)).unwrap();
        assert!(escaped.text == text && escaped.bundle.is_none());
    }
    for malformed in [
        "PCEA2:[\"msg\", null]",
        "PCER3:[\"caption\",null,[]]",
        "PCEA7:[1,2]",
    ] {
        assert!(attachment::parse(malformed).is_err());
    }
}

#[test]
fn an_edit_replaces_the_text_and_keeps_files_and_stickers() {
    let file = File {
        name: "proof.png",
        mime: "image/png",
        data: b"synthetic payload",
        spoiler: false,
    };
    let (secret, blobs) = attachment::seal(CHANNEL, AUTHOR, "before", &[file]).unwrap();
    let payload: Value = serde_json::from_str(&secret[6..]).unwrap();
    let bundle = payload[1].clone();
    let mut manifest = bundle.clone();
    let digest = encode(Sha256::digest(&blobs[0]));
    manifest
        .as_array_mut()
        .unwrap()
        .push(json!([[digest, 0, 17, "proof.png"]]));
    let stickers = json!([["100000000000000003", "wave", 1]]);
    let legacy = format!(
        r#"{{"v":1,"m":"before","a":{{"i":{},"k":{},"c":1,"r":{}}}"#,
        bundle[0], bundle[1], bundle[3]
    );
    // Each body with the text the Electron client writes for the same edit.
    for (body, edited) in [
        ("before".to_owned(), "after".to_owned()),
        (
            format!("PCEA2:{}", json!(["PCEA2:before", null])),
            "after".to_owned(),
        ),
        (
            secret.to_string(),
            format!("PCEA2:{}", json!(["after", bundle])),
        ),
        (
            format!("PCEA3:{}", json!(["before", manifest])),
            format!("PCEA3:{}", json!(["after", manifest])),
        ),
        (
            format!("PCER2:{}", json!(["before", null, stickers])),
            format!("PCER2:{}", json!(["after", null, stickers])),
        ),
        (
            format!("PCER3:{}", json!(["before", manifest, stickers])),
            format!("PCER3:{}", json!(["after", manifest, stickers])),
        ),
        (
            format!("PCEA1:{legacy}}}"),
            format!("PCEA2:{}", json!(["after", bundle])),
        ),
        (
            format!(r#"PCER1:{legacy},"s":[{{"i":"100000000000000003","n":"wave","f":1}}]}}"#),
            format!("PCER2:{}", json!(["after", bundle, stickers])),
        ),
    ] {
        let before = attachment::parse(&body).unwrap();
        let rewritten = attachment::retext(&body, "after").unwrap();
        assert_eq!(*rewritten, edited, "{body}");
        let after = attachment::parse(&rewritten).unwrap();
        assert_eq!(after.text, "after");
        assert_eq!(after.stickers, before.stickers);
        assert_eq!(
            after.bundle.as_ref().map(|b| (b.id(), b.root_hash(), b.count())),
            before.bundle.as_ref().map(|b| (b.id(), b.root_hash(), b.count())),
        );
        if let Some(bundle) = after.bundle {
            assert!(bundle.open(CHANNEL, AUTHOR, &blobs).is_ok());
        }
    }
    // Text that looks like a reserved body stays text, and a caption can be removed.
    let reserved = attachment::retext("before", "PCEA2:literal").unwrap();
    assert_eq!(attachment::parse(&reserved).unwrap().text, "PCEA2:literal");
    assert_eq!(
        *attachment::retext(&secret, "").unwrap(),
        format!("PCEA2:{}", json!(["", bundle]))
    );
    // A message cannot be edited down to nothing, past the text limit, or when
    // its text lives in a detached file.
    assert!(attachment::retext("before", "").is_err());
    assert!(attachment::retext(&format!("PCEA2:{}", json!(["PCEA2:x", null])), "").is_err());
    assert!(attachment::retext("before", &"x".repeat(2001)).is_err());
    assert!(attachment::retext(&secret, &"x".repeat(2001)).is_err());
    assert!(attachment::retext(&format!("PCET1:{}", json!([bundle, 0])), "after").is_err());
    assert!(attachment::retext("PCEA2:hello", "after").is_err());
}

#[test]
fn rejects_unsafe_names_mime_and_empty_files() {
    for name in [
        "",
        "../secret",
        r"..\file",
        "C:stream",
        "con.txt",
        "COM¹.data",
        "evil\u{202e}txt",
        ".",
        "note.",
    ] {
        assert!(!attachment::safe_filename(name));
    }
    for (mime, bytes) in [("text/plain\n", &b"x"[..]), ("text/plain", &b""[..])] {
        assert!(
            attachment::seal(
                CHANNEL,
                AUTHOR,
                "",
                &[File {
                    name: "x",
                    mime,
                    data: bytes,
                    spoiler: false
                }]
            )
            .is_err()
        );
    }
}
