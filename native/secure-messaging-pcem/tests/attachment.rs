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
fn a_text_too_long_for_its_envelope_is_the_last_file_of_the_bundle() {
    let photo = File { name: "photo.png", mime: "image/png", data: b"synthetic payload", spoiler: true };
    // Longer than a message, and text that would be markup elsewhere.
    let text = "PCEA2:[\"\u{1f512}\n".repeat(1000);
    for files in [&[][..], &[photo]] {
        let (secret, blobs) = attachment::seal_detached(CHANNEL, AUTHOR, &text, files).unwrap();
        assert_eq!(blobs.len(), files.len() + 1);
        // As the Electron client writes one, and reads: it refuses any other
        // spelling of the same.
        let payload: Value = serde_json::from_str(secret.strip_prefix("PCET1:").unwrap()).unwrap();
        assert_eq!(payload.to_string(), secret[6..]);
        assert_eq!((payload.as_array().unwrap().len(), &payload[0][2], &payload[1]), (2, &json!(blobs.len()), &json!(files.len())));
        assert!(secret.len() < 200, "{}", secret.len());
        let content = attachment::parse(&secret).unwrap();
        assert_eq!((content.text.as_str(), content.detached), ("", Some(files.len())));
        let opened = content.bundle.unwrap().open(CHANNEL, AUTHOR, &blobs).unwrap();
        let own = opened.last().unwrap();
        assert_eq!((own.name.as_str(), own.mime.as_str(), own.spoiler), ("message.txt", attachment::DETACHED_MIME, false));
        assert!(own.width.is_none() && own.description.is_none());
        assert_eq!(own.data.as_slice(), text.as_bytes());
        assert!(opened.iter().zip(files).all(|(plain, input)| plain.name == input.name && **plain.data == *input.data));
    }
    assert!(attachment::seal_detached(CHANNEL, AUTHOR, "", &[]).is_err());
    assert!(attachment::seal_detached(CHANNEL, AUTHOR, "text", &[photo; 10]).is_err(), "a message holds ten files");
    assert!(attachment::seal_detached(CHANNEL, AUTHOR, "text", &[photo; 9]).is_ok());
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

/// What a host that downloads and opens a large file itself relies on:
/// `sealed` gives each file's key, `open_in_place` opens it without a copy
/// and clears it when it fails, `commits_to` checks the ciphertexts' digests
/// against the bundle, and `frame` reads the file's description from the
/// start of its plaintext alone.
#[test]
fn a_host_opens_each_file_alone_as_the_bundle_does() {
    let video = vec![7u8; 70_000];
    let files = [
        File {
            name: "clip.mp4",
            mime: "video/mp4",
            data: &video,
            spoiler: false,
        },
        File {
            name: "note.txt",
            mime: "text/plain",
            data: b"second",
            spoiler: true,
        },
    ];
    let (secret, blobs) = attachment::seal(CHANNEL, AUTHOR, "", &files).unwrap();
    let bundle = attachment::parse(&secret).unwrap().bundle.unwrap();

    let digests: Vec<[u8; 32]> = blobs.iter().map(|b| Sha256::digest(b).into()).collect();
    assert!(bundle.commits_to(&digests));
    let mut altered = digests.clone();
    altered[1][0] ^= 1;
    assert!(!bundle.commits_to(&altered), "another ciphertext");
    let mut swapped = digests.clone();
    swapped.swap(0, 1);
    assert!(!bundle.commits_to(&swapped), "another order");
    assert!(!bundle.commits_to(&digests[..1]), "a file left out");

    for (index, (blob, input)) in blobs.iter().zip(&files).enumerate() {
        let sealed = bundle.sealed(CHANNEL, AUTHOR, index).unwrap();
        let mut plain = blob.clone();
        attachment::open_in_place(&sealed.key, &sealed.nonce, sealed.aad.as_bytes(), &mut plain).unwrap();

        // The host hands the plugin only the plaintext's first bytes and
        // its length.
        let prefix = &plain[..plain.len().min(4 + 8192 + 64)];
        let (info, start) = bundle.frame(index, prefix, plain.len()).unwrap();
        assert!(
            info.name == input.name
                && info.mime == input.mime
                && info.spoiler == input.spoiler
                && info.size == input.data.len()
        );
        assert_eq!(&plain[start..], input.data);
        assert!(bundle.frame(index, prefix, plain.len() + 1).is_err(), "a length the file does not have");
        assert!(bundle.frame(index, &prefix[..3], plain.len()).is_err(), "a prefix without the frame");
        assert!(bundle.frame(index, &prefix[..start - 1], plain.len()).is_err(), "a cut frame");
        assert!(bundle.frame(files.len(), prefix, plain.len()).is_err(), "a file the bundle does not have");

        let mut tampered = blob.clone();
        let middle = tampered.len() / 2;
        tampered[middle] ^= 1;
        assert!(
            attachment::open_in_place(&sealed.key, &sealed.nonce, sealed.aad.as_bytes(), &mut tampered).is_err()
        );
        assert!(tampered.is_empty(), "a file that fails is cleared");

        let other = bundle.sealed(CHANNEL, AUTHOR, 1 - index).unwrap();
        let mut wrong = blob.clone();
        assert!(attachment::open_in_place(&other.key, &other.nonce, other.aad.as_bytes(), &mut wrong).is_err());
        let elsewhere = bundle.sealed(AUTHOR, CHANNEL, index).unwrap();
        let mut moved = blob.clone();
        assert!(
            attachment::open_in_place(&elsewhere.key, &elsewhere.nonce, elsewhere.aad.as_bytes(), &mut moved).is_err(),
            "another conversation and author"
        );
    }
    assert!(bundle.sealed(CHANNEL, AUTHOR, files.len()).is_err());
    assert!(bundle.sealed("not a snowflake", AUTHOR, 0).is_err());

    let mut short = vec![1u8; 15];
    assert!(attachment::open_in_place(&[0; 32], &[0; 12], b"", &mut short).is_err());
    assert!(short.is_empty());
}

/// An ISO media box around `parts`.
fn boxed(kind: &[u8; 4], parts: &[&[u8]]) -> Vec<u8> {
    let body = parts.concat();
    [&(8 + body.len() as u32).to_be_bytes()[..], kind, &body].concat()
}

#[test]
fn a_phone_videos_track_matrix_turns_its_preview() {
    // A track header's body, matrix and size. Version 1 has wider time fields.
    let tkhd = |version: u8, [a, b, c, d]: [i32; 4], (width, height): (i32, i32)| {
        let mut header = vec![0; if version == 1 { 52 } else { 40 }];
        header[0] = version;
        for value in [a, b, 0, c, d, 0, height, 0, 1 << 14, width, height] {
            header.extend_from_slice(&(value << 16).to_be_bytes());
        }
        header
    };
    let movie = |headers: &[&[u8]]| {
        let tracks: Vec<Vec<u8>> =
            headers.iter().map(|&header| boxed(b"trak", &[&boxed(b"tkhd", &[header])])).collect();
        let parts: Vec<&[u8]> = tracks.iter().map(Vec::as_slice).collect();
        boxed(b"moov", &parts)
    };
    let size = attachment::encoded_video_dimensions;
    let (wide, turn) = ((1920, 1080), [0, 1, -1, 0]);
    for version in [0, 1] {
        let video = |matrix| movie(&[&tkhd(version, matrix, wide)]);
        assert_eq!(size(&video([1, 0, 0, 1])), Some((1920, 1080)));
        assert_eq!(size(&video([-1, 0, 0, -1])), Some((1920, 1080)));
        assert_eq!(size(&video(turn)), Some((1080, 1920)));
        assert_eq!(size(&video([0, -1, 1, 0])), Some((1080, 1920)));
        assert_eq!(size(&video([0, 0, 0, 0])), Some((1920, 1080)));
        // An audio track has no size: the video track after it is the one shown.
        let audio = tkhd(version, [1, 0, 0, 1], (0, 0));
        assert_eq!(size(&movie(&[&audio, &tkhd(version, turn, wide)])), Some((1080, 1920)));
        assert_eq!(size(&movie(&[&audio])), None);
        // Cut inside the track header, or past the movie's end.
        let mut cut = tkhd(version, turn, wide);
        cut.truncate(cut.len() - 4);
        assert_eq!(size(&movie(&[&cut])), None);
        let mut truncated = video(turn);
        truncated.pop();
        assert_eq!(size(&truncated), None);
    }
}

fn ispe(width: u32, height: u32) -> Vec<u8> {
    boxed(b"ispe", &[&[0; 4], &width.to_be_bytes(), &height.to_be_bytes()])
}

/// A HEIC laid out as an iPhone writes one: the sizes of two 512x512 tiles
/// and a 320x240 thumbnail come before the 4032x3024 grid that is the
/// primary item, which `angle` quarter turns rotate. `wide` writes version 1
/// item IDs and 16-bit property indices.
fn iphone_heic(angle: u8, primary: bool, wide: bool) -> Vec<u8> {
    let ipco = boxed(
        b"ipco",
        &[
            &boxed(b"hvcC", &[&[1; 23]]),
            &ispe(512, 512),
            &boxed(b"hvcC", &[&[1; 23]]),
            &ispe(320, 240),
            &ispe(4032, 3024),
            &boxed(b"irot", &[&[angle]]),
            &boxed(b"pixi", &[&[0, 0, 0, 0, 3, 8, 8, 8]]),
        ],
    );
    // Items 1 and 2 are tiles, 49 the grid and 50 its thumbnail. 0x80 marks
    // a property essential.
    let items: [(u32, &[u8]); 4] = [(1, &[0x81, 2]), (2, &[0x81, 2]), (49, &[5, 0x86, 7]), (50, &[0x83, 4])];
    let version = u8::from(wide);
    let mut ipma = vec![version, 0, 0, version];
    ipma.extend_from_slice(&(items.len() as u32).to_be_bytes());
    for (item, properties) in items {
        let id = item.to_be_bytes();
        ipma.extend_from_slice(if wide { &id[..] } else { &id[2..] });
        ipma.push(properties.len() as u8);
        for &property in properties {
            if wide {
                ipma.extend_from_slice(&[property & 0x80, property & 0x7f]);
            } else {
                ipma.push(property);
            }
        }
    }
    let id = 49u32.to_be_bytes();
    let pitm = boxed(b"pitm", &[&[version, 0, 0, 0], if wide { &id[..] } else { &id[2..] }]);
    let hdlr = boxed(b"hdlr", &[&[0; 8], b"pict", &[0; 13]]);
    let iprp = boxed(b"iprp", &[&ipco, &boxed(b"ipma", &[&ipma])]);
    let meta = if primary {
        boxed(b"meta", &[&[0; 4], &hdlr, &pitm, &iprp])
    } else {
        boxed(b"meta", &[&[0; 4], &hdlr, &iprp])
    };
    [boxed(b"ftyp", &[b"heic", &[0; 4], b"mif1heic"]), meta, boxed(b"mdat", &[&[7; 64]])].concat()
}

/// The size the metadata of `data`, sealed as `mime`, carries once opened.
fn sealed_size(mime: &str, data: &[u8]) -> Option<(u32, u32)> {
    let file = File { name: "photo.heic", mime, data, spoiler: false };
    let (secret, blobs) = attachment::seal(CHANNEL, AUTHOR, "", &[file]).unwrap();
    let bundle = attachment::parse(&secret).unwrap().bundle.unwrap();
    let opened = bundle.open(CHANNEL, AUTHOR, &blobs).unwrap();
    opened[0].width.zip(opened[0].height)
}

#[test]
fn heif_photos_are_sealed_at_their_primary_items_size_as_shown() {
    for wide in [false, true] {
        let photo = iphone_heic(0, true, wide);
        assert_eq!(attachment::iso_media_mime(&photo), Some("image/heic"));
        assert_eq!(sealed_size("image/heic", &photo), Some((4032, 3024)));
        assert_eq!(sealed_size("image/heic", &iphone_heic(1, true, wide)), Some((3024, 4032)));
        assert_eq!(attachment::encoded_image_dimensions(&iphone_heic(2, true, wide)), Some((4032, 3024)));
        assert_eq!(attachment::encoded_image_dimensions(&iphone_heic(3, true, wide)), Some((3024, 4032)));
    }
    // Without `pitm`, the largest size, unturned.
    assert_eq!(sealed_size("image/heic", &iphone_heic(1, false, false)), Some((4032, 3024)));
    // AVIF is read the same way.
    let mut avif = iphone_heic(1, true, false);
    avif[8..12].copy_from_slice(b"avif");
    assert_eq!(attachment::iso_media_mime(&avif), Some("image/avif"));
    assert_eq!(sealed_size("image/avif", &avif), Some((3024, 4032)));
}

#[test]
fn an_ftyp_that_runs_to_or_past_the_end_is_read_to_the_end() {
    let mime = attachment::iso_media_mime;
    assert_eq!(mime(b"\0\0\0\0ftypmif1\0\0\0\0heic"), Some("image/heic"));
    assert_eq!(mime(b"\0\0\x01\0ftypmif1\0\0\0\0avif"), Some("image/avif"));
    assert_eq!(mime(b"\0\0\0\x01ftyp\0\0\0\0\0\0\0\x1cmif1\0\0\0\0heic"), Some("image/heic"));
    assert_eq!(mime(b"\0\0\0\x10ftypmif1\0\0\0\0heic"), Some("image/heif"), "a brand past the box");
    assert_eq!(mime(b"\0\0\0\x14ftypM4A \0\0\0\0isom"), Some("audio/mp4"));
    assert_eq!(mime(b"\0\0\0\x01ftyp\0\0\0\0"), None, "a cut 64-bit size");
    assert_eq!(mime(b"\0\0\0\x07ftypheic"), None, "no box is smaller than its header");
    assert_eq!(mime(b"\0\0\0\x14moovheic\0\0\0\0"), None);
}

#[test]
fn cut_or_corrupt_iso_media_is_read_without_panicking() {
    let photo = iphone_heic(1, true, true);
    for end in 0..=photo.len() {
        let _ = (attachment::iso_media_mime(&photo[..end]), attachment::encoded_image_dimensions(&photo[..end]));
    }
    for at in 0..photo.len() {
        for byte in [0x00, 0x01, 0x07, 0x10, 0x7f, 0x80, 0xff] {
            let mut bad = photo.clone();
            bad[at] = byte;
            let _ = (attachment::iso_media_mime(&bad), attachment::encoded_image_dimensions(&bad));
        }
    }
    // Garbage after a valid `ftyp`, and a `meta` holding only garbage.
    let ftyp = boxed(b"ftyp", &[b"heic", &[0; 4]]);
    for tail in [&[0xffu8; 40][..], &[0; 40], &[0, 0, 0, 1, b'm', b'e', b't', b'a', 0xff, 0xff]] {
        let garbage = [&ftyp[..], tail].concat();
        assert_eq!(attachment::encoded_image_dimensions(&garbage), None);
        let wrapped = [&ftyp[..], &boxed(b"meta", &[&[0; 4], tail])].concat();
        assert_eq!(attachment::encoded_image_dimensions(&wrapped), None);
    }
}
