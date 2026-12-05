//! `test/vectors/android-v3.json`: the frames Android's room machine sends for
//! a handshake and complete transfers. Every frame must open here, carry the
//! same payload, re-encrypt to the same bytes, and the transfer must pass the
//! receiver's checks.

mod common;

use std::sync::Arc;

use common::*;
use protocol::constants::MAX_FILE_CHUNKS;
use protocol::ctrl::{self, Ctrl};
use protocol::frame::{
    self, FrameType, Role, RoomKey, SessionNonces, TransferId, TransferKeyCache,
};
use protocol::json::JsonValue;
use protocol::transfers::{RxPhase, RxStateMachine};

#[test]
fn every_android_frame_opens_reencrypts_identically_and_the_transfer_verifies() {
    let root = android();
    assert_eq!(root.s("format"), "darkp2p/v3");
    let room = RoomKey::from_slice(&root.hex("roomKey")).unwrap();
    let nonces =
        SessionNonces::from_slices(&root.hex("initNonce"), &root.hex("respNonce")).unwrap();
    let mut keys = TransferKeyCache::new(room.clone(), nonces, 64);
    let frames = root.arr("frames");
    assert_eq!(frames.len(), 4 + 6 + 70 + 6 + 12 + 1);

    let transfer = root.obj("transfer");
    let transfer_id = TransferId::from_slice(&transfer.hex("transferId")).unwrap();
    let mut rx: Option<RxStateMachine> = None;
    let mut acks = Vec::new();

    for f in frames.iter().map(|f| f.as_obj().unwrap()) {
        let ft = FrameType::from_wire(f.int("type") as u8).unwrap();
        let role = Role::from_wire(f.int("role") as u8).unwrap();
        let id = TransferId::from_slice(&f.hex("transferId")).unwrap();
        let seq = f.int("seq") as u64;
        let bytes = f.hex("frame");
        let key = if ft == FrameType::Hello {
            Arc::new(frame::hello_key(&room, &id))
        } else {
            keys.get(&id)
        };
        let decoded = frame::decode(&bytes, role, |_, _, _| Ok(key.clone()))
            .unwrap_or_else(|e| panic!("seq {seq}: {e}"));
        assert_eq!(
            (decoded.frame_type, decoded.transfer_id, decoded.seq),
            (ft, id, seq)
        );
        assert_eq!(decoded.payload, f.hex("payload"));
        // Same key, same IV: our encoder writes Android's exact bytes.
        let iv: [u8; 12] = bytes[21..33].try_into().unwrap();
        assert_eq!(
            frame::encode(ft, role, &id, seq, &decoded.payload, &key, &iv).unwrap(),
            bytes
        );

        let json = f.get("json").and_then(JsonValue::as_str);
        if ft == FrameType::Data {
            assert!(json.is_none());
            if id == transfer_id {
                let ack = rx
                    .as_mut()
                    .unwrap()
                    .on_data(seq, decoded.payload.len())
                    .unwrap();
                acks.extend(ack);
            } else {
                assert_eq!(seq, 0xFFFF_FFFF);
            }
            continue;
        }
        let json = json.expect("control frames list their JSON");
        assert_eq!(decoded.payload, json.as_bytes());
        let msg = Ctrl::decode(json.as_bytes()).unwrap();
        assert_ne!(msg, Ctrl::Unknown, "{json}");
        if id != transfer_id {
            continue;
        }
        match (&msg, role) {
            (Ctrl::Meta(raw), Role::Initiator) => {
                let meta = ctrl::parse_meta(raw).unwrap();
                assert_eq!(meta.size as i64, transfer.int("size"));
                assert_eq!(meta.chunks as i64, transfer.int("chunks"));
                assert!(meta.chunks <= MAX_FILE_CHUNKS);
                rx = Some(RxStateMachine::new(meta));
            }
            (Ctrl::Accept, Role::Responder) => rx.as_mut().unwrap().accept().unwrap(),
            (Ctrl::Done { .. }, Role::Initiator) => {
                acks.push(rx.as_mut().unwrap().on_done(seq, &msg).unwrap())
            }
            (Ctrl::Ack { seq: s, .. }, Role::Responder) => {
                assert!(acks.contains(&(*s as u64)), "ack {s}")
            }
            (Ctrl::Complete, Role::Responder) => rx.as_mut().unwrap().complete().unwrap(),
            other => panic!("unexpected {other:?}"),
        }
    }
    let rx = rx.unwrap();
    assert_eq!(rx.phase(), RxPhase::Complete);
    assert_eq!(acks, [64, 70]);
}
