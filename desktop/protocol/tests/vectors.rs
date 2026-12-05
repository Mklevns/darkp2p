//! `test/vectors/v3.json`, produced by the web client's own code: same
//! constants, keys, frame bytes and decisions.

mod common;

use std::collections::BTreeMap;
use std::sync::Arc;

use common::*;
use protocol::backoff::reconnect_delay;
use protocol::budget::{self, RelayBudget};
use protocol::bytes::{self, base64url_encode};
use protocol::candidates::exposes_ip;
use protocol::constants::*;
use protocol::ctrl::{self, AbortReason, Ctrl, DeclineReason};
use protocol::frame::{
    self, AeadKey, FrameError, FrameType, Role, RoomKey, SessionNonces, TransferId,
    TransferKeyCache,
};
use protocol::json::{self, JsonValue};
use protocol::link::{RoomLink, parse_fragment};
use protocol::sas;

#[test]
fn format() {
    assert_eq!(v3().s("format"), "darkp2p/v3");
}

#[derive(Debug, PartialEq)]
enum C {
    N(i64),
    Ns(Vec<i64>),
    Ss(Vec<String>),
}

#[test]
fn constants_match_the_page() {
    let ours: BTreeMap<&str, C> = [
        ("FRAME_TYPE_HELLO", C::N(FRAME_TYPE_HELLO.into())),
        ("FRAME_TYPE_CTRL", C::N(FRAME_TYPE_CTRL.into())),
        ("FRAME_TYPE_DATA", C::N(FRAME_TYPE_DATA.into())),
        (
            "LEGACY_FRAME_TYPES",
            C::Ns(LEGACY_FRAME_TYPES.iter().map(|&t| t.into()).collect()),
        ),
        ("ROLE_INITIATOR", C::N(ROLE_INITIATOR.into())),
        ("ROLE_RESPONDER", C::N(ROLE_RESPONDER.into())),
        ("FRAME_HEADER_LEN", C::N(FRAME_HEADER_LEN as i64)),
        ("FRAME_OVERHEAD", C::N(FRAME_OVERHEAD as i64)),
        ("FRAME_IV_LEN", C::N(FRAME_IV_LEN as i64)),
        ("FRAME_TAG_LEN", C::N(FRAME_TAG_LEN as i64)),
        ("TRANSFER_ID_LEN", C::N(TRANSFER_ID_LEN as i64)),
        ("SESSION_NONCE_LEN", C::N(SESSION_NONCE_LEN as i64)),
        ("ROOM_KEY_LEN", C::N(ROOM_KEY_LEN as i64)),
        ("ACK_EVERY", C::N(ACK_EVERY as i64)),
        ("TX_WINDOW", C::N(TX_WINDOW as i64)),
        ("RAM_MODE_MAX_BYTES", C::N(RAM_MODE_MAX_BYTES as i64)),
        ("ACCEPT_TIMEOUT_MS", C::N(ACCEPT_TIMEOUT_MS)),
        ("ACK_STALL_MS", C::N(ACK_STALL_MS)),
        ("COMPLETE_TIMEOUT_MS", C::N(COMPLETE_TIMEOUT_MS)),
        ("MAX_FILE_CHUNKS", C::N(MAX_FILE_CHUNKS as i64)),
        ("RECONNECT_BASE_MS", C::N(RECONNECT_BASE_MS)),
        ("RECONNECT_MAX_MS", C::N(RECONNECT_MAX_MS)),
        ("RECONNECT_STABLE_MS", C::N(RECONNECT_STABLE_MS)),
        ("RELAY_CTRL_RESERVE", C::N(RELAY_CTRL_RESERVE as i64)),
        ("RELAY_MIN_REMAINING", C::N(RELAY_MIN_REMAINING as i64)),
        ("RELAY_BUSY_RETRY_MS", C::N(RELAY_BUSY_RETRY_MS)),
        (
            "ABORT_REASONS",
            C::Ss(ABORT_REASONS.iter().map(|s| s.to_string()).collect()),
        ),
        (
            "DECLINE_REASONS",
            C::Ss(DECLINE_REASONS.iter().map(|s| s.to_string()).collect()),
        ),
        ("CHUNK_SIZE", C::N(CHUNK_SIZE as i64)),
        ("HIGH_WATER", C::N(HIGH_WATER as i64)),
        ("HELLO_TIMEOUT_MS", C::N(HELLO_TIMEOUT_MS)),
        (
            "TRANSFER_KEY_CACHE_MAX",
            C::N(TRANSFER_KEY_CACHE_MAX as i64),
        ),
        ("SEEN_TRANSFER_IDS_MAX", C::N(SEEN_TRANSFER_IDS_MAX as i64)),
        (
            "ENDED_TRANSFER_IDS_MAX",
            C::N(ENDED_TRANSFER_IDS_MAX as i64),
        ),
        ("RX_MAX_PENDING_CHUNKS", C::N(RX_MAX_PENDING_CHUNKS as i64)),
        ("RX_MAX_PENDING_CTRL", C::N(RX_MAX_PENDING_CTRL as i64)),
        ("TX_WATCHDOG_MS", C::N(TX_WATCHDOG_MS)),
        ("FULL_RETRY_MS", C::N(FULL_RETRY_MS)),
    ]
    .into_iter()
    .collect();
    let theirs: BTreeMap<&str, C> = v3()
        .obj("constants")
        .iter()
        .map(|(k, v)| {
            let c = match v {
                JsonValue::Num(_) => C::N(int(v)),
                JsonValue::Arr(items) if items.iter().all(|i| matches!(i, JsonValue::Str(_))) => {
                    C::Ss(
                        items
                            .iter()
                            .map(|i| i.as_str().unwrap().to_owned())
                            .collect(),
                    )
                }
                JsonValue::Arr(items) => C::Ns(items.iter().map(int).collect()),
                other => panic!("unexpected constant {other:?}"),
            };
            (k, c)
        })
        .collect();
    // Same names on both sides: a constant added to the page must be added here too.
    assert_eq!(
        theirs.keys().collect::<Vec<_>>(),
        ours.keys().collect::<Vec<_>>()
    );
    for (name, value) in &theirs {
        assert_eq!(value, &ours[name], "{name}");
    }
}

#[test]
fn links_parse_as_the_page_parses_them() {
    let vectors = list(v3(), "links");
    assert!(vectors.len() >= 15);
    for v in vectors {
        let name = v.s("name");
        // location.hash.slice(1): the page drops the first character, whatever it is.
        let hash = v.s("hash");
        let fragment = hash.char_indices().nth(1).map_or("", |(i, _)| &hash[i..]);
        let parsed = parse_fragment(fragment);
        if !v.boolean("valid") {
            assert!(parsed.is_none(), "{name}");
            continue;
        }
        let (room_id, key) = parsed.unwrap_or_else(|| panic!("{name}"));
        assert_eq!(room_id, v.s("roomId"), "{name}");
        assert_eq!(
            key.to_base64url(),
            base64url_encode(&v.hex("key")),
            "{name}"
        );
        let link = RoomLink {
            origin: "https://darkp2p.com".into(),
            room_id,
            key,
        };
        assert_eq!(link.fragment(), v.s("fragment"), "{name}");
    }
}

#[test]
fn hkdf_matches_the_page_and_rfc_5869() {
    let vectors = list(v3(), "hkdf");
    assert!(vectors.len() >= 9);
    for v in vectors {
        let okm = frame::hkdf_sha256::<32>(&v.hex("ikm"), &v.hex("salt"), &v.hex("info"));
        assert_eq!(bytes::to_hex(okm.as_ref()), v.s("okm"), "{}", v.s("name"));
        // From protocol inputs too: the derived key seals like the raw one.
        if let Some(kind) = v.get("kind").and_then(JsonValue::as_str) {
            let room = RoomKey::from_slice(&v.hex("roomKey")).unwrap();
            let id = TransferId::from_slice(&v.hex("transferId")).unwrap();
            let derived = match kind {
                "hello" => frame::hello_key(&room, &id),
                _ => frame::transfer_key(
                    &room,
                    &id,
                    &SessionNonces::from_slices(&v.hex("initNonce"), &v.hex("respNonce")).unwrap(),
                ),
            };
            let raw = AeadKey::from_raw(&arr32(&v.hex("okm")));
            let seal = |k: &AeadKey| {
                frame::encode(FrameType::Data, Role::Initiator, &id, 1, b"x", k, &[0; 12]).unwrap()
            };
            assert_eq!(seal(&derived), seal(&raw), "{}", v.s("name"));
        }
    }
}

#[test]
fn aad_layout() {
    for v in list(v3(), "aad") {
        let aad = frame::aad(
            FrameType::from_wire(v.int("type") as u8).unwrap(),
            Role::from_wire(v.int("role") as u8).unwrap(),
            &TransferId::from_slice(&v.hex("transferId")).unwrap(),
            v.int("seq") as u64,
        );
        assert_eq!(bytes::to_hex(&aad), v.s("aad"));
    }
}

#[test]
fn frames_same_keys_same_bytes_and_they_decode() {
    let group = v3().obj("frames");
    let room = RoomKey::from_slice(&group.hex("roomKey")).unwrap();
    let nonces =
        SessionNonces::from_slices(&group.hex("initNonce"), &group.hex("respNonce")).unwrap();
    let mut cache = TransferKeyCache::new(room.clone(), nonces, 64);
    let frames: Vec<_> = group
        .arr("frames")
        .iter()
        .map(|f| f.as_obj().unwrap())
        .collect();
    assert!(frames.len() >= 20);
    for v in frames {
        let name = v.s("name");
        let ft = FrameType::from_wire(v.int("type") as u8).unwrap();
        let role = Role::from_wire(v.int("role") as u8).unwrap();
        let id = TransferId::from_slice(&v.hex("transferId")).unwrap();
        let seq = v.int("seq") as u64;
        let iv: [u8; 12] = v.hex("iv").try_into().unwrap();
        let key = if ft == FrameType::Hello {
            Arc::new(frame::hello_key(&room, &id))
        } else {
            cache.get(&id)
        };
        // Our derived key encrypts to the page's exact bytes, so it is the same key.
        let ours = frame::encode(ft, role, &id, seq, &v.hex("payload"), &key, &iv).unwrap();
        assert_eq!(bytes::to_hex(&ours), v.s("frame"), "{name}");
        let raw = frame::encode(
            ft,
            role,
            &id,
            seq,
            &v.hex("payload"),
            &AeadKey::from_raw(&arr32(&v.hex("key"))),
            &iv,
        )
        .unwrap();
        assert_eq!(bytes::to_hex(&raw), v.s("frame"), "{name}");

        let decoded = frame::decode(&v.hex("frame"), role, |_, _, _| Ok(key.clone())).unwrap();
        assert_eq!(decoded.frame_type, ft, "{name}");
        assert_eq!(decoded.transfer_id, id, "{name}");
        assert_eq!(decoded.seq, seq, "{name}");
        assert_eq!(decoded.payload, v.hex("payload"), "{name}");
        // Reflection: the sender's own role as the peer role fails.
        assert_eq!(
            frame::decode(&v.hex("frame"), role.peer(), |_, _, _| Ok(key.clone())).unwrap_err(),
            FrameError::Auth,
            "{name}"
        );
    }
}

#[test]
fn control_messages_serialize_to_the_pages_exact_json() {
    let group = v3().obj("frames");
    let init_nonce = group.hex("initNonce");
    let mut produced = vec![
        ctrl::hello(&init_nonce, &[], None),
        ctrl::hello_ack(None),
        ctrl::meta("report.pdf", 40_000, "application/pdf", 3),
        ctrl::meta("ünïcødé – 文件.bin", 0, "", 0),
        ctrl::done(3, 40_000),
        ctrl::accept(),
        ctrl::complete(),
        ctrl::ack(64, false),
        ctrl::ack(3, true),
    ];
    produced.extend(DeclineReason::ALL.map(ctrl::decline));
    produced.extend(AbortReason::ALL.map(ctrl::abort));
    let mut theirs: Vec<String> = group
        .arr("frames")
        .iter()
        .filter_map(|f| {
            f.as_obj()
                .unwrap()
                .get("json")
                .and_then(JsonValue::as_str)
                .map(str::to_owned)
        })
        .collect();
    produced.sort();
    theirs.sort();
    assert_eq!(produced, theirs);
    for j in &theirs {
        assert_ne!(Ctrl::decode(j.as_bytes()).unwrap(), Ctrl::Unknown, "{j}");
    }
}

#[test]
fn refused_frames_are_refused_for_the_same_reason() {
    let group = v3().obj("framesBad");
    let room = RoomKey::from_slice(&group.hex("roomKey")).unwrap();
    let nonces =
        SessionNonces::from_slices(&group.hex("initNonce"), &group.hex("respNonce")).unwrap();
    let mut cache = TransferKeyCache::new(room, nonces, 1024);
    let base = group.hex("base");
    let peer = Role::from_wire(group.int("peerRole") as u8).unwrap();
    let mut code =
        |bytes: &[u8], role: Role| match frame::decode(bytes, role, |id, _, _| Ok(cache.get(id))) {
            Ok(_) => "ok",
            Err(e) => e.code(),
        };
    assert_eq!(code(&base, peer), "ok");

    let flips = group.arr("bitFlips");
    assert_eq!(flips.len(), base.len() * 8);
    for flip in flips {
        let f = flip.as_arr().unwrap();
        let (index, bit) = (int(&f[0]) as usize, int(&f[1]));
        let mut t = base.clone();
        t[index] ^= 1 << bit;
        assert_eq!(
            code(&t, peer),
            f[2].as_str().unwrap(),
            "byte {index} bit {bit}"
        );
    }
    for trunc in group.arr("truncations") {
        let t = trunc.as_arr().unwrap();
        let len = int(&t[0]) as usize;
        assert_eq!(
            code(&base[..len], peer),
            t[1].as_str().unwrap(),
            "length {len}"
        );
    }
    for v in group.arr("others").iter().map(|o| o.as_obj().unwrap()) {
        let role = Role::from_wire(v.int("peerRole") as u8).unwrap();
        assert_eq!(code(&v.hex("frame"), role), v.s("code"), "{}", v.s("name"));
    }
}

#[test]
fn transfer_key_cache_evicts_the_least_recently_used() {
    let room = RoomKey::new(std::array::from_fn(|i| i as u8));
    let nonces = SessionNonces::new([1; 32], [2; 32]);
    let ids: Vec<TransferId> = (0..12u8).map(|i| TransferId::new([i; 16])).collect();
    for v in list(v3(), "transferKeyCache") {
        let mut cache = TransferKeyCache::new(room.clone(), nonces.clone(), v.int("max") as usize);
        let mut last: BTreeMap<usize, Arc<AeadKey>> = BTreeMap::new();
        let hits: Vec<bool> = v.arr("hits").iter().map(|h| h.as_bool().unwrap()).collect();
        for (step, i) in v.arr("order").iter().map(|o| int(o) as usize).enumerate() {
            let key = cache.get(&ids[i]);
            let hit = last.get(&i).is_some_and(|k| Arc::ptr_eq(k, &key));
            assert_eq!(hit, hits[step], "max {} step {step}", v.int("max"));
            last.insert(i, key);
        }
    }
}

#[test]
fn meta_validation() {
    let vectors = list(v3(), "meta");
    assert!(vectors.len() >= 30);
    for v in vectors {
        let j = v.s("json");
        let result = match Ctrl::decode(j.as_bytes()) {
            Ok(Ctrl::Meta(raw)) => ctrl::parse_meta(&raw),
            Ok(_) => Err(ctrl::ProtocolError::integrity("Not a meta frame")),
            Err(e) => Err(e),
        };
        match v.get("meta").and_then(JsonValue::as_obj) {
            Some(expected) => {
                let m = result.unwrap_or_else(|e| panic!("{j}: {e}"));
                assert_eq!(m.name, expected.s("name"), "{j}");
                assert_eq!(m.size as i64, expected.int("size"), "{j}");
                assert_eq!(m.mime, expected.s("mime"), "{j}");
                assert_eq!(m.chunks as i64, expected.int("chunks"), "{j}");
            }
            None => assert_eq!(result.unwrap_err().reason.wire(), v.s("error"), "{j}"),
        }
    }
}

#[test]
fn relay_budget() {
    let group = v3().obj("relayBudget");
    for v in group.arr("wireBytes").iter().map(|o| o.as_obj().unwrap()) {
        assert_eq!(
            budget::wire_bytes(v.int("size") as u64, v.int("chunkSize") as u64),
            v.int("wireBytes") as u128,
            "size {}",
            v.int("size")
        );
    }
    for run in group.arr("runs").iter().map(|o| o.as_obj().unwrap()) {
        let name = run.s("name");
        let init = run.obj("init");
        let b = RelayBudget::of(
            init.get("cap").and_then(JsonValue::as_safe_integer),
            init.get("remaining").and_then(JsonValue::as_safe_integer),
        );
        if run.get("error").is_some() {
            assert!(b.is_none(), "{name}");
            continue;
        }
        let mut b = b.unwrap_or_else(|| panic!("{name}"));
        for step in run.arr("steps").iter().map(|o| o.as_obj().unwrap()) {
            let args = step.arr("args");
            match step.s("op") {
                // The page ignores anything but a positive integer.
                "charge" => {
                    if let Some(n) = args[0].as_safe_integer().filter(|n| *n > 0) {
                        b.charge(n as u64);
                    }
                }
                "fits" => assert_eq!(
                    b.fits(int(&args[0]) as u64, int(&args[1]) as u64),
                    step.boolean("ret"),
                    "{name}"
                ),
                op => panic!("unknown op {op}"),
            }
            assert_eq!(b.remaining() as i64, step.int("remaining"), "{name}");
        }
    }
    assert_eq!(
        RelayBudget::from_ready(None, None, false).remaining(),
        budget::FALLBACK_CAP_FREE
    );
    assert_eq!(
        RelayBudget::from_ready(Some(10), Some(11), true).cap(),
        budget::FALLBACK_CAP_PRO
    );
    assert_eq!(
        RelayBudget::from_ready(Some(10), Some(7), true).remaining(),
        7
    );
}

#[test]
fn reconnect_delay_matches() {
    let vectors = list(v3(), "reconnectDelay");
    assert!(vectors.len() >= 80);
    for v in vectors {
        // A fractional attempt count is not an integer to the page, which then uses 0.
        let attempt = v.field("attempt").as_safe_integer().unwrap_or(0);
        let rand = v.field("rand").as_f64().unwrap();
        assert_eq!(
            reconnect_delay(attempt, rand),
            v.int("delayMs"),
            "attempt {attempt} rand {rand}"
        );
    }
}

#[test]
fn candidates_that_expose_an_address() {
    let vectors = list(v3(), "candidates");
    assert!(vectors.len() >= 25);
    for v in vectors {
        let c = v.field("candidate").as_obj();
        let field = |k: &str| c.and_then(|c| c.get(k)).and_then(JsonValue::as_str);
        let exposes = exposes_ip(
            field("candidate"),
            field("type"),
            field("address"),
            field("relatedAddress"),
        );
        assert_eq!(
            exposes,
            v.boolean("exposesIp"),
            "{}",
            json::stringify(v.field("candidate"))
        );
    }
}

#[test]
fn safety_numbers_and_their_hellos() {
    let vectors = list(v3(), "sas");
    assert!(vectors.len() >= 8);
    for v in vectors {
        let name = v.s("name");
        let room = RoomKey::from_slice(&v.hex("roomKey")).unwrap();
        let nonces = SessionNonces::from_slices(&v.hex("initNonce"), &v.hex("respNonce")).unwrap();
        let init_sas = arr32(&v.hex("initSasNonce"));
        let resp_sas = arr32(&v.hex("respSasNonce"));
        assert_eq!(
            bytes::to_hex(&sas::commit(&init_sas)),
            v.s("initCommit"),
            "{name}"
        );
        assert_eq!(
            bytes::to_hex(&sas::commit(&resp_sas)),
            v.s("respCommit"),
            "{name}"
        );
        assert!(sas::opens(&v.hex("initCommit"), &init_sas), "{name}");
        assert!(!sas::opens(&v.hex("initCommit"), &resp_sas), "{name}");
        assert_eq!(
            sas::number(&room, v.s("roomId"), &nonces, &init_sas, &resp_sas).as_deref(),
            Some(v.s("number")),
            "{name}"
        );
        // The page's hello and hello-ack, byte for byte, when both sides offer sas.
        assert_eq!(
            ctrl::hello(&v.hex("initNonce"), &["sas"], Some(&sas::commit(&init_sas))),
            v.s("initHello"),
            "{name}"
        );
        assert_eq!(
            ctrl::hello_ack(Some(&init_sas)),
            v.s("initHelloAck"),
            "{name}"
        );
    }
}
