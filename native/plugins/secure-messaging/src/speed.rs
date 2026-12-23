//! How long Secure Messaging's own work takes, with a vault as large as one
//! in daily use: its record of read messages is full. Prints a table:
//!
//! `cargo test --release -p protonncord-secure-messaging-plugin speed -- --ignored --nocapture`
use super::*;
use std::hint::black_box;

const ME: &str = "1100000000000000001";
const GROUP: &str = "1200000000000000001";
const PEERS: usize = 8;
const READ: u64 = 4096;
const PAGE: u64 = 50;

struct World {
    state: State,
    peers: Vec<(String, pcem::Identity)>,
    /// The newest page: each message's ID, author and envelope.
    page: Vec<(u64, String, String)>,
}

fn peer_id(index: usize) -> String {
    (1_100_000_000_000_000_010 + index as u64).to_string()
}

fn message_id(at: u64, index: u64) -> u64 {
    ((at - 1_420_070_400_000) << 22) | index
}

fn incoming<'a>(id: &'a str, author: &'a str, wire: &'a str, at: u64) -> Incoming<'a> {
    Incoming { channel: GROUP, author, message: id, content: wire, created: at, edited: None }
}

fn world(conversations: u64) -> World {
    let now = pcem::now();
    let mut state = State::new(pcem::Identity::generate(now).unwrap());
    let peers: Vec<_> = (0..PEERS).map(|index| (peer_id(index), pcem::Identity::generate(now).unwrap())).collect();
    for (id, identity) in &peers {
        let public = identity.public(id).unwrap();
        state.observe_announcement(public.clone(), now, now, now);
        state.verify(id, &public.fingerprint).unwrap();
    }
    let members = Snapshot { kind: Kind::GroupDm, participant_user_ids: peers.iter().map(|(id, _)| id.clone()).collect() };
    state.enable_chat(GROUP, members.clone()).unwrap();
    for index in 1..conversations {
        state.enable_chat(&(1_200_000_000_000_000_001 + index).to_string(), members.clone()).unwrap();
    }
    let mine = state.identity.public(ME).unwrap();
    let mut page = Vec::new();
    for index in 0..READ {
        let (author, identity) = &peers[index as usize % PEERS];
        let at = now - (READ - index) * 1000;
        let wire = pcem::encrypt(identity, author, GROUP, std::slice::from_ref(&mine), "see you at the station at eight", &[], at, index + 1).unwrap();
        let id = message_id(at, index);
        let text = id.to_string();
        let envelope = parsed::Parsed::parse(&wire, GROUP, author).unwrap();
        state.record(&incoming(&text, author, &wire, at), &envelope).unwrap();
        if index >= READ - PAGE {
            page.push((id, author.clone(), wire));
        }
    }
    World { state, peers, page }
}

/// The median of `times` runs of `work`, in microseconds.
fn timed(times: usize, mut work: impl FnMut()) -> f64 {
    let mut taken: Vec<f64> = (0..times)
        .map(|_| {
            let started = Instant::now();
            work();
            started.elapsed().as_secs_f64() * 1e6
        })
        .collect();
    taken.sort_by(f64::total_cmp);
    taken[times / 2]
}

fn say(what: &str, micros: f64) {
    println!("SPEED {what:<58} {micros:>12.1} us");
}

#[test]
#[ignore = "prints how long things take; run it alone, in release"]
fn speed() {
    let World { state, peers, page } = world(20);
    let channel: u64 = GROUP.parse().unwrap();

    say("open a row already read (per row)", timed(20, || {
        for (id, author, wire) in &page {
            assert!(matches!(open_row(&state, ME, channel, author, *id, black_box(wire)), Some(Row::Opened(_))));
        }
    }) / PAGE as f64);

    let now = pcem::now();
    let fresh: Vec<_> = (0..200u64)
        .map(|index| {
            let (author, identity) = &peers[index as usize % PEERS];
            let mine = state.identity.public(ME).unwrap();
            let wire = pcem::encrypt(identity, author, GROUP, &[mine], "a new message", &[], now, READ + index + 1).unwrap();
            (message_id(now, index), author.clone(), wire)
        })
        .collect();
    let mut next = fresh.iter();
    say("open a new row (per row)", timed(200, || {
        let (id, author, wire) = next.next().unwrap();
        assert!(matches!(open_row(&state, ME, channel, author, *id, black_box(wire)), Some(Row::Opened(_))));
    }));

    // Written there by a verified member, but for others.
    let other = peers[1].1.public(&peers[1].0).unwrap();
    let closed = pcem::encrypt(&peers[0].1, &peers[0].0, GROUP, &[other], "not for you", &[], now, 1_000_000).unwrap();
    say("a row this account cannot read (20 conversations)", timed(20, || {
        assert!(open_row(&state, ME, channel, &peers[0].0, message_id(now, 900), black_box(&closed)).is_none());
    }));
    let many = world(200).state;
    let _ = &many;
    let mut wide = state.clone();
    wide.conversations.clone_from(&many.conversations);
    say("a row this account cannot read (200 conversations)", timed(5, || {
        assert!(open_row(&wide, ME, channel, &peers[0].0, message_id(now, 900), black_box(&closed)).is_none());
    }));

    let members: Vec<String> = peers.iter().map(|(id, _)| id.clone()).collect();
    let messages = || -> Vec<DiscordMessage> {
        page.iter()
            .map(|(id, author, wire)| DiscordMessage {
                attachments: Vec::new(),
                channel_id: None,
                id: id.to_string(),
                author: DiscordAuthor { id: author.clone() },
                content: wire.clone(),
                edited_timestamp: None,
            })
            .collect()
    };
    say("check a page of 50 already read", timed(20, || {
        let mut next = state.clone();
        assert_eq!(reader::accept_history(&mut next, ME, GROUP, &members, messages()).1.len(), PAGE as usize);
    }));

    say("copy the state, as each send does", timed(200, || drop(black_box(state.clone()))));

    let root = tempfile::tempdir().unwrap();
    let windows = vault::Windows::Direct;
    let (vault, _) = Vault::open(root.path(), ME, windows).unwrap();
    say("write the vault", timed(20, || vault.save(&state).unwrap()));
    drop(vault);
    say("read the vault", timed(10, || drop(Vault::open(root.path(), ME, windows).unwrap())));

    let (vault, _) = Vault::open(root.path(), ME, windows).unwrap();
    let mut account = Account::new(ME.parse().unwrap(), vault, state.clone(), Arc::default(), LegacyVaultStatus::NotFound);
    account.seal_text(GROUP, "warm").unwrap();
    say("seal a text for a group of 8", timed(40, || drop(account.seal_text(GROUP, "on my way").unwrap())));
    account.state.shared_identity = true;
    say("the first text of a minute, OneKey identity", timed(10, || {
        account.reserved = 0;
        drop(account.seal_text(GROUP, "on my way").unwrap());
    }));

    account.state.shared_identity = false;
    let video = vec![7u8; 25 << 20];
    let file = FileToSeal { name: "clip.mp4", mime: "video/mp4", data: &video, spoiler: false };
    let seal = |caption| prepared::Bundle::seal(ME.parse().unwrap(), channel, caption, std::slice::from_ref(&file)).unwrap().0;
    say("a 25 MB file, sealed when its message is sent", timed(5, || {
        let bundle = seal("look at this");
        drop(account.seal_body(GROUP, &bundle.body, &[]).unwrap());
        // Its copies are kept for the sender's row, not erased here.
        std::mem::forget(bundle);
    }));
    let mut ready: Vec<_> = (0..5).map(|_| seal("")).collect();
    say("the same, sealed while it was written", timed(5, || {
        let bundle = ready.pop().unwrap().with_text("look at this").unwrap();
        drop(account.seal_body(GROUP, &bundle.body, &[]).unwrap());
        std::mem::forget(bundle);
    }));
}
