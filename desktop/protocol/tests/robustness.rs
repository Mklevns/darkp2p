//! A port of Android's `RobustnessTest`: hostile and random input to every
//! parser. The only acceptable failures are the declared ones, and nothing
//! panics.

mod harness;

use harness::Rng;
use protocol::bytes::{self, base64url_decode, base64url_encode};
use protocol::candidates::{self, IceMode};
use protocol::ctrl::{self, AbortReason, Ctrl};
use protocol::frame::{
    self, AeadKey, FrameError, FrameType, MAX_SEQ, Role, RoomKey, SessionNonces, TransferId,
};
use protocol::json::{self, JsonValue};
use protocol::link::{RoomLink, parse_fragment};

fn random_text(rng: &mut Rng, alphabet: &[char], max: usize) -> String {
    let n = rng.below(max);
    (0..n)
        .map(|_| alphabet[rng.below(alphabet.len())])
        .collect()
}

#[test]
fn json_random_text_either_parses_or_fails_and_what_parses_round_trips() {
    let mut rng = Rng::new(99);
    let alphabet: Vec<char> = "{}[]\",:\\ \n\t0123456789.-+eEtruefalsn\u{0}\u{e9}\u{1F600}abu"
        .chars()
        .collect();
    let mut parsed = 0;
    for _ in 0..200_000 {
        if let Ok(value) = json::parse(&random_text(&mut rng, &alphabet, 24)) {
            parsed += 1;
            let text = json::stringify(&value);
            assert_eq!(json::stringify(&json::parse(&text).unwrap()), text);
        }
    }
    assert!(
        parsed > 1000,
        "the alphabet should produce some valid JSON ({parsed})"
    );
}

#[test]
fn json_the_grammar_is_jsons_not_a_superset() {
    for bad in [
        "",
        " ",
        "{",
        "[1,]",
        "{\"a\":1,}",
        "{'a':1}",
        "{a:1}",
        "01",
        "1.",
        ".5",
        "+1",
        "1e",
        "0x10",
        "NaN",
        "Infinity",
        "undefined",
        "tru",
        "nul",
        "\"\\x41\"",
        "\"\\u12\"",
        "\"a\nb\"",
        "\"unterminated",
        "[1 2]",
        "{\"a\" 1}",
        "1 2",
        "// c\n1",
        "\u{a0}1",
        "\"\\ud800\\u\"",
    ] {
        assert!(json::parse(bad).is_err(), "{bad:?}");
    }
    assert_eq!(json::parse(" -0.5E+3 ").unwrap(), JsonValue::Num(-500.0));
    assert_eq!(
        json::parse(r#"{"a":1,"a":2}"#)
            .unwrap()
            .as_obj()
            .unwrap()
            .get("a"),
        Some(&JsonValue::Num(2.0))
    );
    let mut bom = vec![0xEF, 0xBB, 0xBF];
    bom.extend_from_slice(b"null");
    assert_eq!(json::parse_utf8(&bom).unwrap(), JsonValue::Null);
    assert!(json::parse(&format!("{}{}", "[".repeat(100), "]".repeat(100))).is_err());
    assert_eq!(
        json::stringify(&JsonValue::Arr(vec![
            JsonValue::Null,
            JsonValue::Bool(true),
            JsonValue::Num(1.5),
            JsonValue::Num(-3.0)
        ])),
        "[null,true,1.5,-3]"
    );
}

#[test]
fn control_frames_anything_that_is_not_a_json_object_or_array_is_an_integrity_error() {
    for bad in ["", "7", "\"x\"", "null", "true", "{", "{\"type\":}"] {
        assert_eq!(
            Ctrl::decode(bad.as_bytes()).unwrap_err().reason,
            AbortReason::Integrity,
            "{bad}"
        );
    }
    assert_eq!(Ctrl::decode(b"[]").unwrap(), Ctrl::Unknown);
    assert_eq!(Ctrl::decode(b"{}").unwrap(), Ctrl::Unknown);
    assert_eq!(Ctrl::decode(br#"{"type":7}"#).unwrap(), Ctrl::Unknown);
    assert!(matches!(
        Ctrl::decode(br#"{"type":"hello","v":"3"}"#).unwrap(),
        Ctrl::Hello {
            version_ok: false,
            nonce: None,
            ..
        }
    ));
    let Ctrl::Hello {
        version_ok: true,
        nonce: Some(nonce),
        ..
    } = Ctrl::decode(br#"{"type":"hello","v":3.0,"nonce":"x"}"#).unwrap()
    else {
        panic!("v:3.0 is version 3");
    };
    assert_eq!(nonce, "x");
    assert_eq!(
        Ctrl::decode(br#"{"type":"ack","seq":5}"#).unwrap(),
        Ctrl::Ack {
            seq: 5,
            done: false,
            valid: true
        }
    );
    assert!(matches!(
        Ctrl::decode(br#"{"type":"ack","seq":5,"done":false}"#).unwrap(),
        Ctrl::Ack { valid: false, .. }
    ));
    assert!(matches!(
        Ctrl::decode(br#"{"type":"ack","seq":"5"}"#).unwrap(),
        Ctrl::Ack { valid: false, .. }
    ));
    assert_eq!(
        Ctrl::decode(br#"{"type":"done","chunks":1.5,"size":3}"#).unwrap(),
        Ctrl::Done {
            chunks: None,
            size: Some(3)
        }
    );
    // File names the page would also build from non-text values.
    let name = |raw: &str| {
        let Ctrl::Meta(meta) = Ctrl::decode(
            format!(r#"{{"type":"meta","name":{raw},"size":1,"chunks":1}}"#).as_bytes(),
        )
        .unwrap() else {
            panic!("not a meta");
        };
        ctrl::parse_meta(&meta).unwrap().name
    };
    assert_eq!(name(r#"[1,null,"a",true]"#), "1,,a,true");
    assert_eq!(name("[]"), "");
    assert_eq!(name("{}"), "[object Object]");
    assert_eq!(name("1.5"), "1.5");
    assert_eq!(name("0"), ctrl::DEFAULT_NAME);
    assert_eq!(name(r#""a/b\\c""#), "a_b_c");
}

#[test]
fn frame_decoder_random_bytes_are_refused_with_a_frame_error() {
    let mut rng = Rng::new(99);
    let key = AeadKey::from_raw(&[3; 32]);
    for _ in 0..100_000 {
        let n = rng.below(140);
        let mut b = rng.bytes(n);
        if !b.is_empty() && rng.below(2) == 0 {
            b[0] = 0x20 + rng.below(3) as u8;
        }
        assert!(frame::decode(&b, Role::Initiator, |_, _, _| Ok::<_, FrameError>(&key)).is_err());
    }
}

#[test]
fn the_highest_seq_is_sent_and_read_and_the_next_is_refused() {
    let key = AeadKey::from_raw(&[3; 32]);
    let id = TransferId::new([7; 16]);
    let max = frame::encode(
        FrameType::Data,
        Role::Initiator,
        &id,
        MAX_SEQ,
        b"x",
        &key,
        &[0; 12],
    )
    .unwrap();
    let decoded = frame::decode(&max, Role::Initiator, |_, _, seq| {
        assert_eq!(seq, MAX_SEQ);
        Ok::<_, FrameError>(&key)
    })
    .unwrap();
    assert_eq!(decoded.seq, 0xFFFF_FFFF);
    assert!(
        frame::encode(
            FrameType::Data,
            Role::Initiator,
            &id,
            MAX_SEQ + 1,
            b"x",
            &key,
            &[0; 12]
        )
        .is_err()
    );
}

#[test]
fn links_and_base64_random_text_never_panics() {
    let mut rng = Rng::new(99);
    let alphabet: Vec<char> = "abcdefABCDEF0123456789:-_+/= #?.ghXYZ\n".chars().collect();
    for _ in 0..100_000 {
        let text = random_text(&mut rng, &alphabet, 120);
        parse_fragment(&text);
        RoomLink::parse(&format!("https://darkp2p.com/#{text}"));
        RoomLink::parse(&text);
        base64url_decode(&text);
    }
    // Round trip for every length.
    for n in 0..=70 {
        let b = rng.bytes(n);
        assert_eq!(base64url_decode(&base64url_encode(&b)).unwrap(), b);
        assert_eq!(bytes::from_hex(&bytes::to_hex(&b)).unwrap(), b);
    }
    assert_eq!(base64url_decode("abcde"), None);
    assert_eq!(base64url_decode("ab=d"), None);
    assert_eq!(base64url_decode(" QQ==   ").map(|b| b.len()), Some(1)); // atob ignores whitespace
    assert_eq!(base64url_decode(" Q Q = = "), None); // ...but the page pads before atob sees it, so this fails there too
}

#[test]
fn candidate_policy_relay_mode_lets_nothing_but_blanked_relay_candidates_through() {
    let relay = "candidate:3 1 udp 41885439 198.51.100.9 49200 typ relay raddr 203.0.113.7 rport 61000 generation 0";
    assert_eq!(
        candidates::to_signal(relay, IceMode::Relay).as_deref(),
        Some(
            "candidate:3 1 udp 41885439 198.51.100.9 49200 typ relay raddr 0.0.0.0 rport 0 generation 0"
        )
    );
    assert_eq!(
        candidates::to_signal(relay, IceMode::All).as_deref(),
        Some(relay)
    );
    for dropped in [
        "candidate:1 1 udp 1 192.168.1.2 5 typ host",
        "candidate:2 1 udp 1 203.0.113.7 5 typ srflx raddr 192.168.1.2 rport 5",
        "candidate:4 1 udp 1 203.0.113.7 5 typ prflx",
        "candidate:5 1 udp 1 198.51.100.9 5 typ relay raddr",
        "candidate:5 1 udp 1 198.51.100.9 5 typ relay rport",
        "candidate:6 1 udp 1 198.51.100.9 5 typ",
        "garbage",
        "",
        "   ",
    ] {
        assert_eq!(
            candidates::to_signal(dropped, IceMode::Relay),
            None,
            "{dropped}"
        );
    }
    assert_eq!(candidates::to_signal("", IceMode::All), None);
    // Random candidate-shaped lines: whatever relay mode signals exposes no address.
    let words = [
        "candidate:1",
        "1",
        "udp",
        "tcp",
        "typ",
        "relay",
        "host",
        "srflx",
        "raddr",
        "rport",
        "192.168.1.2",
        "0.0.0.0",
        "::",
        "203.0.113.7",
        "9",
        "x.local",
    ];
    let mut rng = Rng::new(99);
    for _ in 0..100_000 {
        let n = rng.below(14);
        let line = (0..n)
            .map(|_| words[rng.below(words.len())])
            .collect::<Vec<_>>()
            .join(" ");
        if let Some(out) = candidates::to_signal(&line, IceMode::Relay) {
            assert!(
                !candidates::exposes_ip(Some(&out), None, None, None),
                "{line} -> {out}"
            );
        }
    }
}

#[test]
fn key_material_is_overwritten_when_dropped() {
    fn zeroized_on_drop<T: zeroize::ZeroizeOnDrop>() {}
    zeroized_on_drop::<RoomKey>();
    zeroized_on_drop::<SessionNonces>();
    // And never shown.
    let shown = format!(
        "{:?} {:?}",
        RoomKey::new([0xAB; 32]),
        SessionNonces::new([0xCD; 32], [0xEF; 32])
    );
    for hidden in ["abab", "cdcd", "efef", "171", "205"] {
        assert!(!shown.to_lowercase().contains(hidden), "{shown}");
    }
}
