//! A port of Android's `ChatTest`: chat is used only between two clients that
//! both offer it, and can never disturb a file transfer.

mod harness;

use harness::*;
use protocol::bytes::{base64url_decode, base64url_encode};
use protocol::ctrl::{self, Ctrl, capabilities, chat};
use protocol::frame::{self, FrameError, FrameType, Role, RoomKey, SessionNonces};
use protocol::room::*;

const KEY: [u8; 32] = {
    let mut k = [0u8; 32];
    let mut i = 0;
    while i < 32 {
        k[i] = (i * 5) as u8;
        i += 1;
    }
    k
};

/// A peer whose hello offers no chat.
fn no_chat() -> LocalPolicy {
    LocalPolicy {
        chat: false,
        ..LocalPolicy::default()
    }
}

fn pair(a: LocalPolicy, b: LocalPolicy, setup: impl FnOnce(&mut World)) -> (World, usize, usize) {
    pair_with(KEY, a, b, 1, setup)
}

fn chat_on(w: &World, p: usize) -> bool {
    w.peers[p].ready().chat
}

#[test]
fn two_app_peers_chat_in_both_directions_in_order_with_receipts() {
    let tricky = "ünïcødé 文件 😀 \"quoted\" \\ \n line";
    for policy in [LocalPolicy::default(), relay_policy()] {
        let (mut w, a, b) = pair(policy, LocalPolicy::default(), |_| {});
        assert!(chat_on(&w, a) && chat_on(&w, b));
        w.chat(a, 1, "hello");
        w.chat(a, 2, tricky);
        w.chat(b, 10, "hi");
        w.run();
        w.chat(a, 3, "third");
        w.run();
        assert_eq!(w.peers[b].chat_received, ["hello", tricky, "third"]);
        assert_eq!(w.peers[a].chat_received, ["hi"]);
        assert_eq!(w.peers[a].chat_delivered, [1, 2, 3]);
        assert_eq!(w.peers[b].chat_delivered, [10]);
        assert!(w.peers[a].chat_failed.is_empty() && w.peers[b].chat_failed.is_empty());
    }
}

#[test]
fn with_a_peer_that_does_not_offer_chat_nothing_of_it_is_ever_sent() {
    for (pa, pb) in [
        (LocalPolicy::default(), no_chat()),
        (no_chat(), LocalPolicy::default()),
        (relay_policy(), no_chat()),
    ] {
        let (mut w, a, b) = pair(pa, pb, |_| {});
        assert!(!chat_on(&w, a));
        assert!(!chat_on(&w, b));
        let before = w.peers[a].frames().len() + w.peers[b].frames().len();
        w.chat(a, 1, "hello?");
        w.chat(b, 2, "hello?");
        w.run();
        assert_eq!(
            w.peers[a].frames().len() + w.peers[b].frames().len(),
            before
        );
        assert_eq!(w.peers[a].chat_failed, [(1, ChatFailure::Unavailable)]);
        assert_eq!(w.peers[b].chat_failed, [(2, ChatFailure::Unavailable)]);
        assert!(w.peers[a].chat_received.is_empty() && w.peers[b].chat_received.is_empty());
        // Files are unaffected.
        w.send(a, "f", (0..50_000u32).map(|i| i as u8).collect());
        w.run();
        assert_eq!(w.peers[b].committed.len(), 1);
    }
}

#[test]
fn the_hello_without_the_offer_is_the_pages_plain_hello_and_caps_decode_leniently() {
    let nonce = [1u8; 32];
    let encoded = base64url_encode(&nonce);
    assert_eq!(
        ctrl::hello(&nonce, &[], None),
        format!(r#"{{"type":"hello","v":3,"nonce":"{encoded}"}}"#)
    );
    assert_eq!(
        ctrl::hello(&nonce, &["chat"], None),
        format!(r#"{{"type":"hello","v":3,"nonce":"{encoded}","caps":["chat"]}}"#)
    );
    let caps = |json: &str| match Ctrl::decode(json.as_bytes()).unwrap() {
        Ctrl::Hello { caps, .. } => caps,
        other => panic!("{other:?}"),
    };
    assert_eq!(
        caps(r#"{"type":"hello","v":3,"nonce":"x","caps":["chat","future",7,null,"chat"]}"#),
        ["chat", "future"]
    );
    for none in [
        "\"chat\"",
        "{\"chat\":true}",
        "true",
        "null",
        "7",
        "[]",
        "[[\"chat\"]]",
    ] {
        assert!(
            caps(&format!(
                r#"{{"type":"hello","v":3,"nonce":"x","caps":{none}}}"#
            ))
            .is_empty(),
            "{none}"
        );
    }
    let many: Vec<String> = (1..=100).map(|i| format!("\"c{i}\"")).collect();
    assert_eq!(
        caps(&format!(
            r#"{{"type":"hello","v":3,"caps":[{}]}}"#,
            many.join(",")
        ))
        .len(),
        capabilities::MAX_LISTED
    );
}

#[test]
fn chat_while_files_move_in_both_directions_disturbs_neither() {
    let (mut w, a, b) = pair(LocalPolicy::default(), LocalPolicy::default(), |_| {});
    let from_a: Vec<u8> = (0..700 * 16_000 + 9u32)
        .map(|i| i.wrapping_mul(31) as u8)
        .collect();
    let from_b: Vec<u8> = (0..300_000u32).map(|i| i.wrapping_mul(17) as u8).collect();
    w.send(a, "a", from_a.clone());
    w.send(b, "b", from_b.clone());
    let mut n = 0u64;
    for _ in 0..60 {
        w.run_limit(150);
        n += 1;
        w.chat(a, n, &format!("a{n}"));
        n += 1;
        w.chat(b, n, &format!("b{n}"));
    }
    w.run();
    assert_eq!(w.peers[b].committed, [from_a]);
    assert_eq!(w.peers[a].committed, [from_b]);
    // Every message either arrived (in order) or was refused locally because the window was full.
    let sent_by_a: Vec<u64> = (1..=n)
        .step_by(2)
        .filter(|id| w.peers[a].chat_failed.iter().all(|(f, _)| f != id))
        .collect();
    let texts: Vec<String> = sent_by_a.iter().map(|id| format!("a{id}")).collect();
    assert_eq!(w.peers[b].chat_received, texts);
    assert_eq!(w.peers[a].chat_delivered, sent_by_a);
    assert!(
        w.peers[a]
            .chat_failed
            .iter()
            .all(|(_, r)| *r == ChatFailure::Busy)
    );
    assert!(sent_by_a.len() >= 30, "{}", sent_by_a.len());
}

#[test]
fn limits_empty_too_long_and_more_than_eight_awaiting_a_receipt() {
    let (mut w, a, b) = pair(LocalPolicy::default(), LocalPolicy::default(), |_| {});
    w.chat(a, 1, "");
    w.chat(a, 2, &"x".repeat(chat::MAX_TEXT_BYTES + 1));
    w.chat(a, 3, &"é".repeat(chat::MAX_TEXT_BYTES / 2 + 1)); // counted in bytes, not characters
    w.chat(a, 4, &"x".repeat(chat::MAX_TEXT_BYTES));
    w.run();
    assert_eq!(
        w.peers[a].chat_failed,
        [
            (1, ChatFailure::Empty),
            (2, ChatFailure::TooLong),
            (3, ChatFailure::TooLong)
        ]
    );
    assert_eq!(
        w.peers[b]
            .chat_received
            .iter()
            .map(String::len)
            .collect::<Vec<_>>(),
        [chat::MAX_TEXT_BYTES]
    );

    w.peers[a].chat_failed.clear();
    for i in 0..12 {
        w.chat(a, 100 + i, &format!("m{i}")); // all queued before any receipt can come back
    }
    w.run();
    assert_eq!(
        w.peers[a].chat_failed,
        (108..=111)
            .map(|i| (i, ChatFailure::Busy))
            .collect::<Vec<_>>()
    );
    assert_eq!(
        w.peers[a].chat_delivered[1..],
        (100..=107).collect::<Vec<_>>()
    );
    w.chat(a, 200, "after");
    w.run();
    assert_eq!(
        w.peers[b].chat_received.last().map(String::as_str),
        Some("after")
    );
}

#[test]
fn replayed_and_reordered_chat_frames_are_refused_and_nothing_else_is_harmed() {
    let (mut w, a, b) = pair(relay_policy(), LocalPolicy::default(), |_| {});
    w.chat(a, 1, "one");
    w.chat(a, 2, "two");
    w.chat(a, 3, "three");
    w.run();
    assert_eq!(w.peers[b].chat_received, ["one", "two", "three"]);
    let sb = w.socket_of(b);
    let channel = ChannelRef {
        kind: ChannelKind::WsRelay,
        id: sb,
    };
    let sent = w.peers[a].frame_bytes();
    // The relay replays everything a ever sent, then again in reverse.
    for f in sent.iter().chain(sent.iter().rev()) {
        w.post(
            b,
            RoomInput::Frame {
                channel,
                bytes: Bytes(f.clone()),
            },
        );
    }
    w.run();
    assert_eq!(w.peers[b].chat_received, ["one", "two", "three"]);
    w.peers[b].ready();
}

#[test]
fn a_dropped_message_stops_the_stream_instead_of_showing_later_ones_out_of_sequence() {
    let (mut w, a, b) = pair(relay_policy(), LocalPolicy::default(), |_| {});
    w.chat(a, 1, "one");
    w.run();
    // Take a's next two frames off the wire and deliver only the second.
    w.server.relay_active = false; // the relay silently drops what a sends now
    let first = w.handle_raw(
        a,
        RoomInput::SendChat {
            local_id: 2,
            text: "two".into(),
        },
    );
    w.apply(a, first);
    let second = w.handle_raw(
        a,
        RoomInput::SendChat {
            local_id: 3,
            text: "three".into(),
        },
    );
    w.server.relay_active = true;
    w.apply(a, second);
    w.run();
    assert_eq!(w.peers[b].chat_received, ["one"]);
    assert!(w.peers[b].has(Notice::ChatFrameRefused));
    assert_eq!(w.peers[a].chat_delivered, [1]); // 2 and 3 never get a receipt...
    w.peers[b].ready();

    // ...and are reported when the session ends.
    w.drop_conn(b, true);
    w.run();
    assert_eq!(
        w.peers[a].chat_failed,
        [
            (2, ChatFailure::SessionEnded),
            (3, ChatFailure::SessionEnded)
        ]
    );
}

/// The nonce in the hello `p` sent, and the role it sent it in.
fn hello_of(w: &World, p: usize) -> (Role, [u8; 32]) {
    let room = RoomKey::new(KEY);
    for bytes in w.peers[p].frame_bytes() {
        for role in [Role::Initiator, Role::Responder] {
            let decoded = frame::decode(&bytes, role, |id, t, _| match t {
                FrameType::Hello => Ok(Box::new(frame::hello_key(&room, id))),
                _ => Err(FrameError::Stale),
            });
            let Ok(decoded) = decoded else { continue };
            let Ctrl::Hello {
                nonce: Some(nonce), ..
            } = Ctrl::decode(&decoded.payload).unwrap()
            else {
                continue;
            };
            return (role, base64url_decode(&nonce).unwrap().try_into().unwrap());
        }
    }
    panic!("no hello");
}

#[test]
fn a_malformed_frame_on_the_chat_stream_is_refused_and_an_incoming_file_still_arrives() {
    let (mut w, a, b) = pair(relay_policy(), LocalPolicy::default(), |_| {});
    w.chat(a, 1, "one");
    w.run();
    assert_eq!(w.peers[b].chat_received, ["one"]);

    // What a itself could send: frames under the session's key for its chat stream.
    let room = RoomKey::new(KEY);
    let ((role_a, nonce_a), (_, nonce_b)) = (hello_of(&w, a), hello_of(&w, b));
    let session = match role_a {
        Role::Initiator => SessionNonces::new(nonce_a, nonce_b),
        Role::Responder => SessionNonces::new(nonce_b, nonce_a),
    };
    let stream = w.peers[a]
        .frame_bytes()
        .iter()
        .find_map(|bytes| {
            let decoded = frame::decode(bytes, role_a, |id, t, _| match t {
                FrameType::Hello => Err(FrameError::Stale),
                _ => Ok(Box::new(frame::transfer_key(&room, id, &session))),
            })
            .ok()?;
            matches!(Ctrl::decode(&decoded.payload), Ok(Ctrl::Chat { .. }))
                .then_some(decoded.transfer_id)
        })
        .expect("a's chat stream");
    let key = frame::transfer_key(&room, &stream, &session);

    let data: Vec<u8> = (0..300 * 16_000 + 9u32)
        .map(|i| i.wrapping_mul(31) as u8)
        .collect();
    w.send(a, "f", data.clone());
    w.run_limit(150);
    assert!(!w.peers[b].received.is_empty() && w.peers[b].committed.is_empty()); // mid-transfer

    let channel = ChannelRef {
        kind: ChannelKind::WsRelay,
        id: w.socket_of(b),
    };
    let malformed: [&[u8]; 6] = [
        b"7",
        br#"{"type":"chat""#,
        b"null",
        b"\"chat\"",
        b"",
        b"\xff",
    ];
    for payload in malformed {
        let bytes = frame::encode(FrameType::Ctrl, role_a, &stream, 1, payload, &key, &[9; 12]);
        let effects = w.handle_raw(
            b,
            RoomInput::Frame {
                channel,
                bytes: Bytes(bytes.unwrap()),
            },
        );
        w.apply(b, effects);
    }
    // b reads them once the write it is waiting for has finished.
    w.run_limit(20);
    assert_eq!(w.peers[b].count(Notice::ChatFrameRefused), malformed.len());
    assert!(!w.peers[b].received.is_empty() && w.peers[b].committed.is_empty()); // still receiving

    // The stream goes on from the same frame number, and so does the file.
    w.chat(a, 2, "two");
    w.run();
    assert_eq!(w.peers[b].chat_received, ["one", "two"]);
    assert_eq!(w.peers[a].chat_delivered, [1, 2]);
    assert_eq!(w.peers[b].committed, [data]);
    assert!(!w.peers[b].has(Notice::ReceiveAborted));
}

#[test]
fn receipts_confirm_each_message_once_and_malformed_chat_fields_decode_to_refusals() {
    let (mut w, a, b) = pair(LocalPolicy::default(), LocalPolicy::default(), |_| {});
    w.chat(a, 1, "one");
    w.run();
    assert_eq!(w.peers[a].chat_delivered, [1]);
    w.chat(a, 2, "two");
    w.run();
    assert_eq!(w.peers[a].chat_delivered, [1, 2]);
    assert_eq!(
        Ctrl::decode(br#"{"type":"chat-ack","seq":"1"}"#).unwrap(),
        Ctrl::ChatAck { seq: None }
    );
    assert_eq!(
        Ctrl::decode(br#"{"type":"chat-ack"}"#).unwrap(),
        Ctrl::ChatAck { seq: None }
    );
    assert_eq!(
        Ctrl::decode(br#"{"type":"chat","text":7}"#).unwrap(),
        Ctrl::Chat { text: None }
    );
    assert!(w.peers[b].chat_failed.is_empty());
}

#[test]
fn chat_stops_at_the_relay_reserve_and_never_spends_the_rooms_last_budget() {
    let (mut w, a, b) = pair(relay_policy(), LocalPolicy::default(), |w| {
        w.server.cap = 20_000
    });
    for id in 1..=40 {
        w.chat(a, id, &"x".repeat(2_000));
        w.run();
    }
    assert!(!w.peers[a].chat_failed.is_empty());
    assert!(
        w.peers[a]
            .chat_failed
            .iter()
            .all(|(_, r)| *r == ChatFailure::NoRelayBudget)
    );
    assert_eq!(
        w.peers[a].chat_delivered.len(),
        w.peers[b].chat_received.len()
    );
    let remaining = w.peers[a].ready().relay_remaining.unwrap();
    assert!(remaining >= chat::RELAY_RESERVE, "{remaining}");
    assert_eq!(remaining, w.server.cap - w.server.relay_bytes); // still the server's count
    assert_eq!(w.server.dropped_over_cap, 0);
}

#[test]
fn a_new_session_starts_new_chat_streams() {
    let (mut w, a, b) = pair(relay_policy(), LocalPolicy::default(), |_| {});
    w.chat(a, 1, "before");
    w.run();
    w.expire_idle_relay();
    w.run();
    assert_eq!(w.peers[a].state(), RoomState::RelayIdle);
    w.chat(a, 2, "while paused");
    w.run();
    assert_eq!(w.peers[a].chat_failed, [(2, ChatFailure::Unavailable)]);
    w.post(a, RoomInput::ResumeRelay);
    w.run();
    assert!(chat_on(&w, a) && chat_on(&w, b));
    w.chat(a, 3, "after");
    w.chat(b, 4, "back");
    w.run();
    assert_eq!(w.peers[b].chat_received, ["before", "after"]);
    assert_eq!(w.peers[a].chat_received, ["back"]);
    assert_eq!(w.peers[a].chat_delivered, [1, 3]);
}

#[test]
fn message_text_never_appears_in_a_description() {
    let secret = "the launch code";
    let shown = format!(
        "{:?} {:?} {:?}",
        RoomEffect::ChatReceived {
            text: secret.into()
        },
        Ctrl::decode(ctrl::chat(secret).as_bytes()).unwrap(),
        RoomInput::SendChat {
            local_id: 1,
            text: secret.into()
        },
    );
    assert!(!shown.contains(secret), "{shown}");
}
