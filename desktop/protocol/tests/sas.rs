//! A port of Android's `SasTest`: the safety number's commit-and-reveal
//! handshake in the room machine. The web client's vectors are checked in
//! `vectors.rs`.

mod common;
mod harness;

use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::rc::Rc;
use std::sync::Arc;

use common::*;
use harness::*;
use protocol::bytes::{base64url_decode, base64url_encode};
use protocol::ctrl::{self, Ctrl, capabilities};
use protocol::frame::{self, FrameError, FrameType, Role, RoomKey, SessionNonces};
use protocol::json::{self, JsonObject, JsonValue};
use protocol::room::*;
use protocol::sas::{self, SafetyNumber};

const KEY: [u8; 32] = {
    let mut k = [0u8; 32];
    let mut i = 0;
    while i < 32 {
        k[i] = (i * 7 + 3) as u8;
        i += 1;
    }
    k
};

#[test]
fn web_vectors_swapping_roles_changes_the_number_and_the_pages_text_decodes() {
    for v in list(v3(), "sas") {
        let name = v.s("name");
        let room = RoomKey::from_slice(&v.hex("roomKey")).unwrap();
        let nonces = SessionNonces::from_slices(&v.hex("initNonce"), &v.hex("respNonce")).unwrap();
        let init_sas = arr32(&v.hex("initSasNonce"));
        let resp_sas = arr32(&v.hex("respSasNonce"));
        assert_ne!(
            sas::number(&room, v.s("roomId"), &nonces, &resp_sas, &init_sas).as_deref(),
            Some(v.s("number")),
            "{name}"
        );
        let Ctrl::Hello {
            caps, sas_commit, ..
        } = Ctrl::decode(v.s("initHello").as_bytes()).unwrap()
        else {
            panic!("{name}: not a hello");
        };
        assert!(caps.iter().any(|c| c == capabilities::SAS), "{name}");
        assert_eq!(
            base64url_decode(&sas_commit.unwrap()).unwrap(),
            v.hex("initCommit"),
            "{name}"
        );
        let Ctrl::HelloAck { sas_nonce } = Ctrl::decode(v.s("initHelloAck").as_bytes()).unwrap()
        else {
            panic!("{name}: not a hello-ack");
        };
        assert_eq!(
            base64url_decode(&sas_nonce.unwrap()).unwrap(),
            init_sas,
            "{name}"
        );
    }
}

#[test]
fn the_number_is_six_digits_in_two_groups_and_the_room_id_counts_in_any_case() {
    let nonces = SessionNonces::new([1; 32], [2; 32]);
    let room = RoomKey::new(KEY);
    let n = |id: &str| sas::number(&room, id, &nonces, &[3; 32], &[4; 32]);
    let a = n("a1b2c3d4e5f60718293a4b5c6d7e8f90").unwrap();
    let digits: Vec<char> = a.chars().collect();
    assert_eq!(digits.len(), 7, "{a}");
    assert!(
        digits.iter().enumerate().all(|(i, c)| if i == 3 {
            *c == ' '
        } else {
            c.is_ascii_digit()
        }),
        "{a}"
    );
    assert_eq!(n("A1B2C3D4E5F60718293A4B5C6D7E8F90"), Some(a.clone()));
    assert_ne!(n("a1b2c3d4e5f60718293a4b5c6d7e8f91"), Some(a));
    assert_eq!(n("not hex"), None);
}

#[test]
fn older_messages_still_decode_with_no_sas_commit_and_no_sas_nonce() {
    assert_eq!(
        Ctrl::decode(br#"{"type":"hello-ack","v":3}"#).unwrap(),
        Ctrl::HelloAck { sas_nonce: None }
    );
    assert_eq!(
        Ctrl::decode(br#"{"type":"hello-ack","v":3,"sasNonce":7}"#).unwrap(),
        Ctrl::HelloAck { sas_nonce: None }
    );
    assert!(matches!(
        Ctrl::decode(br#"{"type":"hello","v":3,"nonce":"x"}"#).unwrap(),
        Ctrl::Hello {
            sas_commit: None,
            ..
        }
    ));
    assert_eq!(ctrl::hello_ack(None), r#"{"type":"hello-ack","v":3}"#);
}

fn pair(policy: LocalPolicy, seed: u64, setup: impl FnOnce(&mut World)) -> (World, usize, usize) {
    pair_with(KEY, policy, policy, seed, setup)
}

fn number(w: &World, p: usize) -> Option<SafetyNumber> {
    w.peers[p].ready().safety_number
}

#[test]
fn two_peers_show_the_same_number_over_the_relay_and_directly() {
    let mut seen = HashSet::new();
    let policies = [
        LocalPolicy::default(),
        relay_policy(),
        LocalPolicy {
            chat: false,
            ..LocalPolicy::default()
        },
    ];
    for (i, policy) in policies.into_iter().enumerate() {
        let (w, a, b) = pair(policy, 10 * (i as u64 + 1), |_| {});
        let Some(SafetyNumber::Shown(digits)) = number(&w, a) else {
            panic!("{:?}", number(&w, a));
        };
        assert_eq!(number(&w, b), Some(SafetyNumber::Shown(digits.clone())));
        assert!(w.peers[a].has_detail(Notice::SafetyNumber, &digits));
        assert!(w.peers[b].has_detail(Notice::SafetyNumber, &digits));
        seen.insert(digits);
    }
    // Different nonces (seeds) each time: the rooms got different numbers.
    assert_eq!(seen.len(), 3);
}

type Edit = Box<dyn FnMut(Role, JsonObject) -> JsonObject>;

/// Decrypts, edits and re-encrypts hello and hello-ack frames on the relay, as
/// a server that has the link could.
struct Rewriter {
    room: RoomKey,
    nonces: HashMap<Role, [u8; 32]>,
    edit_hello: Edit,
    edit_ack: Edit,
}

impl Rewriter {
    fn install(w: &mut World, edit_hello: Edit, edit_ack: Edit) {
        let rewriter = Rc::new(RefCell::new(Rewriter {
            room: RoomKey::new(KEY),
            nonces: HashMap::new(),
            edit_hello,
            edit_ack,
        }));
        w.server.tamper = Some(Box::new(move |bytes| rewriter.borrow_mut().rewrite(bytes)));
    }

    fn session(&self) -> Option<SessionNonces> {
        Some(SessionNonces::new(
            *self.nonces.get(&Role::Initiator)?,
            *self.nonces.get(&Role::Responder)?,
        ))
    }

    fn key(
        &self,
        frame_type: FrameType,
        id: &frame::TransferId,
    ) -> Result<Arc<frame::AeadKey>, FrameError> {
        if frame_type == FrameType::Hello {
            return Ok(Arc::new(frame::hello_key(&self.room, id)));
        }
        let session = self.session().ok_or(FrameError::Stale)?;
        Ok(Arc::new(frame::transfer_key(&self.room, id, &session)))
    }

    fn rewrite(&mut self, bytes: &[u8]) -> Vec<u8> {
        for role in [Role::Initiator, Role::Responder] {
            let Ok(decoded) = frame::decode(bytes, role, |id, t, _| self.key(t, id)) else {
                continue;
            };
            if decoded.seq != 0 {
                return bytes.to_vec();
            }
            let Ok(JsonValue::Obj(obj)) = json::parse_utf8(&decoded.payload) else {
                return bytes.to_vec();
            };
            let edited = match obj.get("type").and_then(JsonValue::as_str) {
                Some("hello") => {
                    let nonce = obj
                        .get("nonce")
                        .and_then(JsonValue::as_str)
                        .and_then(base64url_decode)
                        .unwrap();
                    self.nonces.insert(role, arr32(&nonce));
                    (self.edit_hello)(role, obj)
                }
                Some("hello-ack") => (self.edit_ack)(role, obj),
                _ => return bytes.to_vec(),
            };
            let key = self.key(decoded.frame_type, &decoded.transfer_id).unwrap();
            let payload = json::stringify(&JsonValue::Obj(edited));
            return frame::encode(
                decoded.frame_type,
                role,
                &decoded.transfer_id,
                0,
                payload.as_bytes(),
                &key,
                &[9; 12],
            )
            .unwrap();
        }
        bytes.to_vec()
    }
}

/// `o` with `key` set to `value`, or removed.
fn with(o: JsonObject, key: &str, value: Option<JsonValue>) -> JsonObject {
    match value {
        Some(v) => {
            let mut o = o;
            o.insert(key, v);
            o
        }
        None => {
            let mut out = JsonObject::new();
            for (k, v) in o.iter().filter(|(k, _)| *k != key) {
                out.insert(k, v.clone());
            }
            out
        }
    }
}

fn unchanged() -> Edit {
    Box::new(|_, o| o)
}

#[test]
fn a_revealed_nonce_that_breaks_the_commitment_fails_the_session_and_it_stays_failed() {
    let bad_ack: Edit = Box::new(|role, o| {
        if role == Role::Initiator {
            with(o, "sasNonce", Some(json::str(base64url_encode(&[5; 32]))))
        } else {
            o
        }
    });
    let (mut w, a, b) = pair(relay_policy(), 1, |w| {
        Rewriter::install(w, unchanged(), bad_ack)
    });
    // The side that received the bad reveal refuses the session.
    let (victim, other) = if w.peers[a].has(Notice::SafetyCheckFailed) {
        (a, b)
    } else {
        (b, a)
    };
    assert_eq!(w.peers[victim].state(), RoomState::SafetyCheckFailed);
    assert!(!w.peers[victim].machine.can_send());
    assert!(!w.peers[other].has(Notice::SafetyCheckFailed));
    // Nothing the peer sends afterwards clears it.
    w.send(other, "f", vec![0; 1000]);
    w.run();
    w.advance(60_000);
    assert_eq!(w.peers[victim].state(), RoomState::SafetyCheckFailed);
    assert!(w.peers[victim].committed.is_empty());
}

#[test]
fn a_peer_without_the_extension_gets_no_number_and_nothing_of_it_is_required() {
    // What an older client sends: no caps, no sasCommit, no sasNonce.
    let strip = || -> Edit {
        Box::new(|role, o| {
            if role == Role::Responder {
                with(
                    with(with(o, "caps", None), "sasCommit", None),
                    "sasNonce",
                    None,
                )
            } else {
                o
            }
        })
    };
    let (mut w, a, b) = pair(relay_policy(), 1, |w| {
        Rewriter::install(w, strip(), strip())
    });
    // The initiator sees an old peer; the old peer never got a reveal to use either.
    let too_old = |p: usize| {
        matches!(
            w.peers[p].state(),
            RoomState::Ready(Ready {
                safety_number: Some(SafetyNumber::PeerTooOld),
                ..
            })
        )
    };
    let (initiator, responder) = if too_old(a) { (a, b) } else { (b, a) };
    assert_eq!(number(&w, initiator), Some(SafetyNumber::PeerTooOld));
    assert!(w.peers[initiator].has(Notice::SafetyNumberPeerTooOld));
    assert!(!matches!(
        number(&w, responder),
        Some(SafetyNumber::Shown(_))
    ));
    // Files still go both ways.
    w.send(initiator, "f", (0..20_000u32).map(|i| i as u8).collect());
    w.run();
    assert_eq!(w.peers[responder].committed.len(), 1);
}

#[test]
fn a_reveal_is_never_sent_before_the_peers_commitment() {
    #[derive(Debug)]
    struct Ack {
        from: Role,
        reveals: bool,
        after_peer_hello: bool,
    }
    let acks: Rc<RefCell<Vec<Ack>>> = Rc::default();
    let seen_hello: Rc<RefCell<HashSet<Role>>> = Rc::default();
    let (seen_h, seen_a, acks_a) = (seen_hello.clone(), seen_hello.clone(), acks.clone());
    let on_hello: Edit = Box::new(move |role, o| {
        seen_h.borrow_mut().insert(role);
        o
    });
    let on_ack: Edit = Box::new(move |role, o| {
        acks_a.borrow_mut().push(Ack {
            from: role,
            reveals: o.get("sasNonce").is_some(),
            after_peer_hello: seen_a.borrow().contains(&role.peer()),
        });
        o
    });
    let (w, a, _) = pair(relay_policy(), 1, |w| {
        Rewriter::install(w, on_hello, on_ack)
    });
    assert!(matches!(number(&w, a), Some(SafetyNumber::Shown(_))));
    let acks = acks.borrow();
    assert!(acks.iter().any(|x| x.reveals));
    assert!(
        acks.iter()
            .filter(|x| x.reveals)
            .all(|x| x.after_peer_hello),
        "{acks:?}"
    );
    let revealing: Vec<Role> = acks.iter().filter(|x| x.reveals).map(|x| x.from).collect();
    let distinct: HashSet<Role> = revealing.iter().copied().collect();
    assert_eq!(distinct.len(), revealing.len(), "each side reveals once");
}
