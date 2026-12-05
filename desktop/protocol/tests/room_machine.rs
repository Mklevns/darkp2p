//! A port of Android's `RoomMachineTest`: two peers, a fake server and fake
//! WebRTC, through every path of the room machine.

mod harness;

use harness::*;
use protocol::budget;
use protocol::candidates::{self, IceMode, MAX_CANDIDATES_PER_PAIRING};
use protocol::constants::{CHUNK_SIZE, ICE_TIMEOUT_MS, TX_WINDOW};
use protocol::ctrl::DeclineReason;
use protocol::room::*;
use protocol::signaling::{ClientMessage, IceServer, ServerMessage};

const KEY: [u8; 32] = {
    let mut k = [0u8; 32];
    let mut i = 0;
    while i < 32 {
        k[i] = (i * 7) as u8;
        i += 1;
    }
    k
};

fn pair(a: LocalPolicy, b: LocalPolicy, setup: impl FnOnce(&mut World)) -> (World, usize, usize) {
    pair_with(KEY, a, b, 1, setup)
}

fn plain() -> (World, usize, usize) {
    pair(LocalPolicy::default(), LocalPolicy::default(), |_| {})
}

fn on_relay() -> (World, usize, usize) {
    pair(relay_policy(), LocalPolicy::default(), |_| {})
}

fn server_error(w: &mut World, p: usize, reason: &str) {
    let socket = w.socket_of(p);
    w.post(
        p,
        RoomInput::Server {
            socket,
            msg: ServerMessage::Error {
                reason: Some(reason.into()),
            },
        },
    );
}

fn ready_msg(cap: i64, remaining: i64) -> ServerMessage {
    ServerMessage::Ready {
        initiator: true,
        ice_servers: vec![],
        turn_enabled: false,
        ws_relay_cap: Some(cap),
        ws_relay_remaining: Some(remaining),
    }
}

fn incoming_phase(w: &World, p: usize) -> Option<&'static str> {
    w.peers[p].machine.incoming().map(|t| t.phase)
}

// ---- Happy paths ----

#[test]
fn direct_tunnel_handshake_then_a_file_each_way_at_once() {
    let (mut w, a, b) = plain();
    w.peers[a].ready_on(Transport::Direct);
    w.peers[b].ready_on(Transport::Direct);
    assert!(w.peers[a].has(Notice::KeyVerified) && w.peers[b].has(Notice::KeyVerified));
    assert!(w.peers[a].machine.can_send());

    let from_a = bytes(300 * 16_000 + 5, 1);
    let from_b = bytes(70_001, 2);
    w.send(a, "a.bin", from_a.clone());
    w.send(b, "b.bin", from_b.clone());
    w.run();
    assert_eq!(w.peers[b].committed, vec![from_a]);
    assert_eq!(w.peers[a].committed, vec![from_b]);
    assert!(w.peers[a].has(Notice::Delivered) && w.peers[b].has(Notice::Delivered));
    assert_eq!(w.peers[a].discarded + w.peers[b].discarded, 0);
    let m = &w.peers[a].machine;
    assert!(m.can_send() && m.outgoing().is_none() && m.incoming().is_none());
    // The second peer joined last: it is the initiator, and the server never saw the SDP's candidates.
    for p in [a, b] {
        for s in w.peers[p].signals() {
            if let ClientMessage::Offer { sdp } | ClientMessage::Answer { sdp } = s {
                assert!(!sdp.contains("a=candidate"));
            }
        }
    }
    // Host candidates were signaled: the address is exposed and says so.
    assert_eq!(
        w.peers[a].ready_on(Transport::Direct).ip,
        IpExposure::Exposed
    );
}

#[test]
fn relay_every_size_around_the_chunk_ack_and_window_boundaries_and_the_budget_mirrors_the_server() {
    let sizes = [
        0,
        1,
        15_999,
        16_000,
        16_001,
        64 * 16_000,
        64 * 16_000 + 1,
        256 * 16_000 + 1,
        600 * 16_000 + 123,
    ];
    let (mut w, a, b) = on_relay();
    w.peers[b].ready_on(Transport::WsRelay);
    assert_eq!(
        w.peers[a].ready_on(Transport::WsRelay).ip,
        IpExposure::Masked
    );
    for (i, size) in sizes.into_iter().enumerate() {
        let data = bytes(size, i as u64);
        let (from, to) = if i % 2 == 0 { (a, b) } else { (b, a) };
        w.send(from, &format!("f{i}"), data.clone());
        w.run();
        assert_eq!(w.peers[to].committed.last(), Some(&data), "size {size}");
        // Both clients count exactly what the server counted.
        let expected = w.server.cap - w.server.relay_bytes;
        assert_eq!(
            w.peers[a].ready_on(Transport::WsRelay).relay_remaining,
            Some(expected),
            "a after {size}"
        );
        assert_eq!(
            w.peers[b].ready_on(Transport::WsRelay).relay_remaining,
            Some(expected),
            "b after {size}"
        );
    }
    assert_eq!(
        w.peers[a].committed.len() + w.peers[b].committed.len(),
        sizes.len()
    );
    assert_eq!(w.server.dropped_over_cap, 0);
}

#[test]
fn the_predicted_relay_cost_of_a_file_is_at_least_what_it_really_costs() {
    for size in [0usize, 1, 16_000, 1_000_000] {
        let (mut w, a, b) = on_relay();
        let before = w.server.relay_bytes;
        w.send(a, "f", bytes(size, 42));
        w.run();
        assert_eq!(w.peers[b].committed.len(), 1);
        let used = w.server.relay_bytes - before;
        assert!(
            u128::from(used) <= budget::wire_bytes(size as u64, CHUNK_SIZE),
            "size {size} used {used}"
        );
    }
}

// ---- Sticky errors ----

#[test]
fn an_altered_key_is_a_mismatch_that_fallbacks_cannot_overwrite_and_a_new_pairing_clears() {
    let mut w = World::new(1);
    let a = w.peer("a", KEY, LocalPolicy::default(), "");
    let b = w.peer("b", [9; 32], LocalPolicy::default(), "");
    w.start(a);
    w.start(b);
    w.run();
    assert_eq!(w.peers[a].state(), RoomState::KeyMismatch);
    assert_eq!(w.peers[b].state(), RoomState::KeyMismatch);
    assert!(!w.peers[a].machine.can_send());

    // Relay events and a forced fallback leave the mismatch in place.
    for reason in ["relay-busy", "relay-idle", "relay-limit-exceeded"] {
        server_error(&mut w, a, reason);
        w.run();
        assert_eq!(w.peers[a].state(), RoomState::KeyMismatch, "{reason}");
    }
    w.post(a, RoomInput::SetPolicy(relay_policy()));
    w.run();
    assert_eq!(w.peers[a].state(), RoomState::KeyMismatch);
    w.post(
        a,
        RoomInput::SendFile {
            name: "x".into(),
            size: 1,
            mime: String::new(),
        },
    );
    w.run();
    assert!(w.peers[a].machine.outgoing().is_none());
    w.advance(60_000);
    assert_eq!(w.peers[a].state(), RoomState::KeyMismatch);

    // The peer leaves: standby. Its mismatch belonged to that pairing.
    w.drop_conn(b, false);
    w.run();
    assert_eq!(w.peers[a].state(), RoomState::WaitingForPeer);
}

#[test]
fn a_legacy_frame_or_a_silent_peer_is_an_outdated_peer() {
    let (mut w, a, b) = on_relay();
    let sa = w.socket_of(a);
    w.post(
        a,
        RoomInput::Frame {
            channel: ChannelRef {
                kind: ChannelKind::WsRelay,
                id: sa,
            },
            bytes: Bytes(vec![0x11, 1, 2, 3]),
        },
    );
    w.run();
    assert_eq!(w.peers[a].state(), RoomState::PeerOutdated);
    w.peers[b].ready_on(Transport::WsRelay);

    // A peer that never sends a hello: outdated after 5 s, not before.
    let mut w = World::new(1);
    let solo = w.peer("solo", KEY, relay_policy(), "");
    w.start(solo);
    w.run();
    let s = w.server.conns[0].socket;
    w.post(
        solo,
        RoomInput::Server {
            socket: s,
            msg: ready_msg(1_000_000, 1_000_000),
        },
    );
    w.run();
    assert!(matches!(w.peers[solo].state(), RoomState::Verifying { .. }));
    w.advance(4_999);
    assert!(matches!(w.peers[solo].state(), RoomState::Verifying { .. }));
    w.advance(2);
    assert_eq!(w.peers[solo].state(), RoomState::PeerOutdated);
}

// ---- Relay states ----

#[test]
fn relay_busy_is_its_own_state_and_is_retried_every_30_seconds() {
    let (mut w, a, b) = pair(relay_policy(), LocalPolicy::default(), |w| {
        w.server.relay_full = true
    });
    assert_eq!(w.peers[a].state(), RoomState::RelayBusy);
    assert!(w.peers[a].has(Notice::RelayBusy));
    // The hello timer was cancelled: no "outdated peer" while the relay is full.
    w.advance(29_000);
    assert_eq!(w.peers[a].state(), RoomState::RelayBusy);
    assert_eq!(w.peers[a].count(Notice::RelayBusy), 1);
    w.advance(2_000);
    assert_eq!(w.peers[a].state(), RoomState::RelayBusy);
    assert_eq!(w.peers[a].count(Notice::RelayBusy), 1); // said once

    w.server.relay_full = false;
    w.advance(30_000);
    w.peers[a].ready_on(Transport::WsRelay);
    w.peers[b].ready_on(Transport::WsRelay);
    w.send(a, "f", bytes(40_000, 42));
    w.run();
    assert_eq!(w.peers[b].committed.len(), 1);
}

#[test]
fn an_idle_relay_pauses_and_resumes_on_request() {
    let (mut w, a, b) = on_relay();
    w.send(a, "f", bytes(5 * 16_000, 42));
    w.run();
    w.expire_idle_relay();
    w.run();
    assert_eq!(w.peers[a].state(), RoomState::RelayIdle);
    assert_eq!(w.peers[b].state(), RoomState::RelayIdle);
    assert!(!w.peers[a].machine.can_send());
    w.advance(60_000);
    assert_eq!(w.peers[a].state(), RoomState::RelayIdle); // idle is not an outdated peer

    w.post(b, RoomInput::ResumeRelay);
    w.run();
    w.peers[a].ready_on(Transport::WsRelay);
    w.peers[b].ready_on(Transport::WsRelay);
    w.send(b, "g", bytes(1234, 42));
    w.run();
    assert_eq!(w.peers[a].committed.len(), 1);
}

#[test]
fn a_spent_relay_budget_is_terminal_for_the_pairing_and_only_a_fresh_pairing_leaves_it() {
    let (mut w, a, b) = pair(relay_policy(), LocalPolicy::default(), |w| {
        w.server.cap = 100_000
    });
    // Too large for what is left: refused before anything is sent.
    let before = w.server.relay_bytes;
    w.send(a, "big", bytes(120_000, 42));
    w.run();
    assert!(w.peers[a].has(Notice::DoesNotFitRelay));
    assert_eq!(w.server.relay_bytes, before);
    assert_eq!(w.peers[b].count(Notice::IncomingOffer), 0);

    // A file that fits uses most of the room.
    w.send(a, "fits", bytes(90_000, 42));
    w.run();
    assert_eq!(w.peers[b].committed.len(), 1);
    let left = w.peers[a]
        .ready_on(Transport::WsRelay)
        .relay_remaining
        .unwrap();
    assert!(left < 10_000);
    w.send(b, "next", bytes(20_000, 42));
    w.run();
    assert!(w.peers[b].has(Notice::DoesNotFitRelay));

    // The server reports the limit: both sides stop for good.
    for p in [a, b] {
        server_error(&mut w, p, "relay-limit-exceeded");
    }
    w.run();
    assert!(matches!(
        w.peers[a].state(),
        RoomState::RelayExhausted { .. }
    ));
    assert!(matches!(
        w.peers[b].state(),
        RoomState::RelayExhausted { .. }
    ));
    let fallbacks = w.server.fallback_requests;
    let upgrades = w.server.upgrades;
    w.advance(10 * 60_000);
    w.post(a, RoomInput::ResumeRelay);
    w.post(
        a,
        RoomInput::SendFile {
            name: "x".into(),
            size: 1,
            mime: String::new(),
        },
    );
    w.run();
    assert!(matches!(
        w.peers[a].state(),
        RoomState::RelayExhausted { .. }
    ));
    assert_eq!(w.server.fallback_requests, fallbacks); // no retry loop
    assert_eq!(w.server.upgrades, upgrades); // no reconnect loop

    // "Force relay" off: a clean rejoin on a new socket, then direct WebRTC.
    let old_socket = w.socket_of(a);
    w.post(a, RoomInput::SetPolicy(LocalPolicy::default()));
    w.advance(2_000);
    assert_ne!(w.socket_of(a), old_socket);
    w.peers[a].ready_on(Transport::Direct);
    w.peers[b].ready_on(Transport::Direct);
    w.send(a, "direct", bytes(300_000, 42));
    w.run();
    assert_eq!(w.peers[b].committed.len(), 2);
}

#[test]
fn a_room_that_rejoins_with_its_budget_already_spent_goes_straight_to_exhausted() {
    let mut w = World::new(1);
    let solo = w.peer("solo", KEY, relay_policy(), "");
    w.start(solo);
    w.run();
    let s = w.server.conns[0].socket;
    w.post(
        solo,
        RoomInput::Server {
            socket: s,
            msg: ready_msg(50_000_000, 4095),
        },
    );
    w.run();
    assert!(matches!(
        w.peers[solo].state(),
        RoomState::RelayExhausted { .. }
    ));
    // It asked for the relay once (so the peer learns of it) and sent no frame.
    assert_eq!(
        w.peers[solo]
            .signals()
            .iter()
            .filter(|m| ***m == ClientMessage::WsFallback)
            .count(),
        1
    );
    assert!(w.peers[solo].frames().is_empty());
}

// ---- Local decisions ----

#[test]
fn hide_my_ip_without_turn_uses_the_relay_and_never_starts_web_rtc() {
    let (w, a, b) = pair(
        LocalPolicy {
            hide_ip: true,
            ..LocalPolicy::default()
        },
        LocalPolicy::default(),
        |_| {},
    );
    let ready = w.peers[a].ready_on(Transport::WsRelay);
    assert!(ready.hide_ip_via_relay);
    assert_eq!(ready.ip, IpExposure::Masked);
    assert!(w.peers[a].has(Notice::RelayActiveHideIpNoPro));
    assert!(w.peers[a].web_rtc_starts().is_empty());
    assert!(w.server.candidates.is_empty());
    w.peers[b].ready_on(Transport::WsRelay);
}

#[test]
fn hide_my_ip_with_turn_signals_relay_candidates_only_with_a_blank_related_address() {
    let hide = LocalPolicy {
        hide_ip: true,
        ..LocalPolicy::default()
    };
    let mut w = World::new(1);
    w.server.turn = true;
    let a = w.peer("a", KEY, hide, "pro");
    let b = w.peer("b", KEY, hide, "");
    w.start(a);
    w.run();
    w.start(b);
    w.run();
    let starts = w.peers[a].web_rtc_starts();
    assert_eq!(starts.len(), 1);
    assert!(matches!(
        starts[0],
        RoomEffect::StartWebRtc {
            mode: IceMode::Relay,
            ..
        }
    ));
    assert!(!w.server.candidates.is_empty());
    for c in &w.server.candidates {
        assert!(format!("{c} ").contains(" typ relay "), "{c}");
        assert!(c.contains("raddr 0.0.0.0 rport 0"), "{c}");
        assert!(!candidates::exposes_ip(Some(c), None, None, None), "{c}");
    }
    let pc = w.peers[a].pc.unwrap();
    w.post(
        a,
        RoomInput::SelectedRoute {
            pc,
            relay: Some(true),
        },
    );
    w.run();
    let ready = w.peers[a].ready_on(Transport::Turn);
    assert_eq!(ready.ip, IpExposure::Masked);
    assert!(!ready.hide_ip_via_relay);
}

#[test]
fn a_tunnel_that_fails_after_it_was_up_waits_for_a_manual_reconnect() {
    let (mut w, a, b) = plain();
    w.send(a, "f", bytes(500_000, 42));
    w.run();
    let signals_before = w.peers[a].signals().len();
    let starts_before = w.peers[a].web_rtc_starts().len();

    let pc = w.peers[a].pc.unwrap();
    w.post(
        a,
        RoomInput::PeerConnectionState {
            pc,
            state: PcState::Disconnected,
        },
    );
    w.run();
    assert_eq!(
        w.peers[a].state(),
        RoomState::Interrupted {
            transport: Transport::Direct,
            can_reconnect: false
        }
    );
    w.post(
        a,
        RoomInput::PeerConnectionState {
            pc,
            state: PcState::Failed,
        },
    );
    w.run();
    assert_eq!(
        w.peers[a].state(),
        RoomState::Interrupted {
            transport: Transport::Direct,
            can_reconnect: true
        }
    );
    w.advance(5 * 60_000);
    // Nothing was signaled and nothing gathered: no relay request, no new session.
    assert_eq!(w.peers[a].signals().len(), signals_before);
    assert_eq!(w.peers[a].web_rtc_starts().len(), starts_before);
    assert!(!w.peers[a].machine.can_send());

    w.post(a, RoomInput::Reconnect);
    w.advance(2_000);
    w.peers[a].ready_on(Transport::Direct);
    w.peers[b].ready_on(Transport::Direct);
    w.send(a, "again", bytes(1000, 42));
    w.run();
    assert_eq!(w.peers[b].committed.len(), 2);
}

#[test]
fn after_a_failed_tunnel_the_peers_relay_request_is_honoured() {
    let (mut w, a, b) = plain();
    let pc = w.peers[a].pc.unwrap();
    w.post(
        a,
        RoomInput::PeerConnectionState {
            pc,
            state: PcState::Failed,
        },
    );
    w.run();
    assert!(matches!(w.peers[a].state(), RoomState::Interrupted { .. }));
    // The other side (a web client) falls back by itself.
    w.post(b, RoomInput::SetPolicy(relay_policy()));
    w.run();
    w.peers[a].ready_on(Transport::WsRelay);
    w.peers[b].ready_on(Transport::WsRelay);
    w.send(b, "f", bytes(50_000, 42));
    w.run();
    assert_eq!(w.peers[a].committed.len(), 1);
}

#[test]
fn before_the_tunnel_first_opens_a_timeout_or_failure_falls_back_to_the_relay() {
    let no_web_rtc = |w: &mut World| w.web_rtc_connects = false;
    let (mut w, a, b) = pair(LocalPolicy::default(), LocalPolicy::default(), no_web_rtc);
    assert!(matches!(w.peers[a].state(), RoomState::Negotiating { .. }));
    w.advance(11_900);
    assert!(matches!(w.peers[a].state(), RoomState::Negotiating { .. }));
    w.advance(200);
    w.peers[a].ready_on(Transport::WsRelay);
    w.peers[b].ready_on(Transport::WsRelay);
    assert!(w.peers[a].has(Notice::WebRtcTimeout) || w.peers[b].has(Notice::WebRtcTimeout));
    // The host candidate signaled during the attempt already reached the peer.
    assert_eq!(
        w.peers[a].ready_on(Transport::WsRelay).ip,
        IpExposure::Exposed
    );

    let (mut w2, c, d) = pair(LocalPolicy::default(), LocalPolicy::default(), no_web_rtc);
    let pc = w2.peers[c].pc.unwrap();
    w2.post(
        c,
        RoomInput::PeerConnectionState {
            pc,
            state: PcState::Failed,
        },
    );
    w2.run();
    w2.peers[c].ready_on(Transport::WsRelay);
    w2.peers[d].ready_on(Transport::WsRelay);
}

fn srflx(public: &str, n: u32) -> String {
    format!(
        "candidate:2 1 udp 1685987071 {public} 4000{n} typ srflx raddr 192.168.1.1{n} rport 5000"
    )
}

fn candidate(w: &mut World, p: usize, line: String) {
    let pc = w.peers[p].pc.unwrap();
    w.post(
        p,
        RoomInput::LocalCandidate {
            pc,
            candidate: line.into(),
            sdp_mid: Some("0".into()),
            sdp_mline_index: Some(0),
        },
    );
}

fn relayed(a_public: Option<&str>, b_public: Option<&str>, connects: bool) -> (Ready, Ready) {
    let (mut w, a, b) = pair(LocalPolicy::default(), LocalPolicy::default(), |w| {
        w.web_rtc_connects = connects
    });
    if let Some(ip) = a_public {
        candidate(&mut w, a, srflx(ip, 0));
    }
    if let Some(ip) = b_public {
        candidate(&mut w, b, srflx(ip, 1));
    }
    w.advance(ICE_TIMEOUT_MS + 100);
    let transport = if connects {
        Transport::Direct
    } else {
        Transport::WsRelay
    };
    (
        w.peers[a].ready_on(transport),
        w.peers[b].ready_on(transport),
    )
}

#[test]
fn a_relay_fallback_between_peers_behind_one_router_is_told_apart_from_any_other() {
    // The same public address on both sides: one router. Both peers see it.
    let (x, y) = relayed(Some("203.0.113.50"), Some("203.0.113.50"), false);
    assert!(x.relayed_on_same_network && y.relayed_on_same_network);
    // Different routers, or an address missing on either side (Tor, a VPN, no STUN): nothing to offer.
    for (pa, pb) in [
        (Some("203.0.113.50"), Some("198.51.100.7")),
        (Some("203.0.113.50"), None),
        (None, None),
    ] {
        let (x, y) = relayed(pa, pb, false);
        assert!(!x.relayed_on_same_network && !y.relayed_on_same_network);
    }
    // Connected directly: there is nothing to fix.
    let (x, y) = relayed(Some("203.0.113.50"), Some("203.0.113.50"), true);
    assert!(!x.relayed_on_same_network && !y.relayed_on_same_network);

    // A new pairing starts from nothing: last time's addresses do not carry over.
    let (mut w, a, b) = pair(LocalPolicy::default(), LocalPolicy::default(), |w| {
        w.web_rtc_connects = false
    });
    candidate(&mut w, a, srflx("203.0.113.50", 0));
    candidate(&mut w, b, srflx("203.0.113.50", 1));
    w.advance(ICE_TIMEOUT_MS + 100);
    assert!(
        w.peers[a]
            .ready_on(Transport::WsRelay)
            .relayed_on_same_network
    );
    w.post(a, RoomInput::Reconnect);
    w.advance(ICE_TIMEOUT_MS + 5_000);
    assert!(
        !w.peers[a]
            .ready_on(Transport::WsRelay)
            .relayed_on_same_network
    );
    assert!(
        !w.peers[b]
            .ready_on(Transport::WsRelay)
            .relayed_on_same_network
    );

    // Only server-reflexive lines carry such an address, and a peer cannot make the set grow without bound.
    assert_eq!(
        candidates::reflexive_address(&srflx("203.0.113.50", 0)).as_deref(),
        Some("203.0.113.50")
    );
    assert_eq!(
        candidates::reflexive_address(
            "candidate:2 1 udp 1 2001:DB8::1 4000 typ srflx raddr :: rport 0"
        )
        .as_deref(),
        Some("2001:db8::1")
    );
    for other in [
        "",
        "candidate:1 1 udp 1 192.168.1.2 5000 typ host",
        "candidate:3 1 udp 1 198.51.100.9 49200 typ relay raddr 203.0.113.7 rport 61000",
        "typ srflx",
        "candidate:2 1 udp 1 203.0.113.50 4000 typ",
    ] {
        assert_eq!(candidates::reflexive_address(other), None, "{other}");
    }
    let (mut w2, c, d) = pair(LocalPolicy::default(), LocalPolicy::default(), |w| {
        w.web_rtc_connects = false
    });
    for i in 0..60 {
        candidate(&mut w2, c, srflx(&format!("203.0.113.{}", i + 1), 0));
    }
    candidate(&mut w2, d, srflx("203.0.113.60", 1));
    w2.advance(ICE_TIMEOUT_MS + 100);
    // The sixtieth address fell outside what is kept: no match, and no error.
    assert!(
        !w2.peers[c]
            .ready_on(Transport::WsRelay)
            .relayed_on_same_network
    );
}

#[test]
fn tor_mode_never_starts_web_rtc_and_signals_no_candidate() {
    let tor = LocalPolicy {
        web_rtc_available: false,
        ..LocalPolicy::default()
    };
    let (mut w, a, b) = pair(tor, LocalPolicy::default(), |_| {});
    w.peers[a].ready_on(Transport::WsRelay);
    w.peers[b].ready_on(Transport::WsRelay);
    assert!(w.peers[a].web_rtc_starts().is_empty());
    assert!(w.peers[a].signals().iter().all(|m| !matches!(
        m,
        ClientMessage::Candidate { .. }
            | ClientMessage::Offer { .. }
            | ClientMessage::Answer { .. }
    )));
    assert_eq!(
        w.peers[a].ready_on(Transport::WsRelay).ip,
        IpExposure::Masked
    );
    // Unticking "force relay" cannot lead to WebRTC either.
    w.post(a, RoomInput::SetPolicy(tor));
    w.advance(5_000);
    assert!(w.peers[a].web_rtc_starts().is_empty());
    assert!(
        w.server
            .candidates
            .iter()
            .all(|c| !c.contains("192.168.1.10"))
    );
}

#[test]
fn at_most_150_candidates_are_signaled_per_pairing() {
    let (mut w, a, _) = pair(LocalPolicy::default(), LocalPolicy::default(), |w| {
        w.web_rtc_connects = false
    });
    for i in 0..400 {
        candidate(
            &mut w,
            a,
            format!("candidate:{i} 1 udp 1 10.0.0.{i} 1 typ host"),
        );
    }
    w.run();
    let signaled = w.peers[a]
        .signals()
        .iter()
        .filter(|m| matches!(m, ClientMessage::Candidate { .. }))
        .count();
    assert_eq!(signaled, MAX_CANDIDATES_PER_PAIRING);
}

// ---- Signaling resilience ----

#[test]
fn reconnect_backoff_doubles_and_resets_only_after_ten_stable_seconds() {
    let mut w = World::new(1);
    let a = w.peer("a", KEY, LocalPolicy::default(), "");
    w.server.reject_upgrades = Some(CloseCause::HttpRejected(429));
    w.start(a);
    w.run();
    let mut delays = Vec::new();
    for _ in 0..7 {
        let delay = w.peers[a].last_reconnect_delay();
        delays.push(delay);
        w.advance(delay);
    }
    assert_eq!(delays, [1000, 2000, 4000, 8000, 16000, 30000, 30000]);
    assert!(matches!(w.peers[a].state(), RoomState::Connecting { .. }));

    // A connection that opens and drops within the stable window keeps the backoff.
    w.server.reject_upgrades = None;
    w.advance(30_000);
    assert_eq!(w.peers[a].state(), RoomState::WaitingForPeer);
    w.advance(9_000);
    w.drop_conn(a, true);
    w.run();
    assert_eq!(w.peers[a].last_reconnect_delay(), 30_000);

    // Ten stable seconds reset it.
    w.advance(30_000);
    w.advance(10_001);
    w.drop_conn(a, true);
    w.run();
    assert_eq!(w.peers[a].last_reconnect_delay(), 1000);
}

#[test]
fn a_rejected_origin_is_fatal_and_never_retried() {
    let mut w = World::new(1);
    let a = w.peer("a", KEY, LocalPolicy::default(), "");
    w.server.reject_upgrades = Some(CloseCause::HttpRejected(403));
    w.start(a);
    w.run();
    assert_eq!(
        w.peers[a].state(),
        RoomState::Fatal(FatalReason::OriginRejected)
    );
    w.advance(10 * 60_000);
    assert_eq!(w.server.upgrades, 1);
}

#[test]
fn losing_signaling_keeps_a_verified_direct_tunnel_and_so_does_the_next_ready() {
    let (mut w, a, b) = plain();
    w.drop_conn(a, true);
    w.run();
    assert!(w.peers[a].has(Notice::SignalingLostTunnelUp));
    assert!(w.peers[b].has(Notice::PeerSignalingAway));
    assert!(w.peers[b].ready_on(Transport::Direct).peer_signaling_away);
    // The tunnel still carries a file while signaling is down.
    w.send(a, "f", bytes(100_000, 42));
    w.run();
    assert_eq!(w.peers[b].committed.len(), 1);

    w.advance(2_000); // a reconnects and both get `ready`
    assert!(w.peers[a].has(Notice::KeptTunnel) && w.peers[b].has(Notice::KeptTunnel));
    assert_eq!(w.peers[a].web_rtc_starts().len(), 1);
    assert!(!w.peers[b].ready_on(Transport::Direct).peer_signaling_away);
    w.send(b, "g", bytes(100_000, 42));
    w.run();
    assert_eq!(w.peers[a].committed.len(), 1);
}

#[test]
fn losing_signaling_on_the_relay_ends_the_session_and_a_reconnect_restores_it() {
    let (mut w, a, b) = on_relay();
    w.send(a, "f", bytes(3_000_000, 42));
    // Drop a's socket in the middle of the transfer.
    w.run_limit(400);
    assert_eq!(incoming_phase(&w, b), Some("receiving"));
    w.drop_conn(a, true);
    w.run();
    assert!(matches!(w.peers[a].state(), RoomState::Connecting { .. }));
    assert_eq!(w.peers[b].state(), RoomState::WaitingForPeer);
    w.advance(2_000);
    w.peers[a].ready_on(Transport::WsRelay);
    w.peers[b].ready_on(Transport::WsRelay);
    assert_eq!(w.peers[b].committed.len() + w.peers[b].received.len(), 0); // nothing half-written survives
    w.send(a, "f", bytes(30_000, 42));
    w.run();
    assert_eq!(w.peers[b].committed.len(), 1);
}

#[test]
fn a_full_room_right_after_a_drop_is_retried_a_full_room_otherwise_is_final() {
    let mut w = World::new(1);
    let a = w.peer("a", KEY, relay_policy(), "");
    let b = w.peer("b", KEY, relay_policy(), "");
    let c = w.peer("c", KEY, LocalPolicy::default(), "");
    w.start(a);
    w.start(b);
    w.run();
    w.peers[b].ready_on(Transport::WsRelay);
    w.start(c);
    w.run();
    assert_eq!(w.peers[c].state(), RoomState::RoomFull);
    let upgrades = w.server.upgrades;
    w.advance(120_000);
    assert_eq!(w.server.upgrades, upgrades);

    // b's connection dropped, but the server still holds its old socket.
    let old = w.server.conn_of(b);
    let old_socket = w.server.conns[old].socket;
    w.post(
        b,
        RoomInput::SignalingClosed {
            socket: old_socket,
            cause: CloseCause::NetworkError,
        },
    );
    w.run();
    w.advance(1_500); // b reconnects: the room looks full
    assert!(matches!(w.peers[b].state(), RoomState::Connecting { .. }));
    assert!(w.server.upgrades > upgrades);
    // The heartbeat reaps the old socket.
    let old = w.server.find(b, old_socket).unwrap();
    w.server.disconnect(&mut w.queue, old, false);
    w.advance(10_000);
    w.peers[a].ready_on(Transport::WsRelay);
    w.peers[b].ready_on(Transport::WsRelay);
}

// ---- Transfer edge cases ----

#[test]
fn decline_cancel_on_either_side_and_a_second_offer_while_busy() {
    let (mut w, a, b) = plain();
    w.peers[b].auto_accept = false;
    w.send(a, "declined", bytes(10, 42));
    w.run();
    assert_eq!(incoming_phase(&w, b), Some("offered"));
    w.post(b, decline(DeclineReason::User));
    w.run();
    assert!(w.peers[a].has(Notice::NotSentDeclined));
    assert!(w.peers[a].machine.outgoing().is_none());

    // The receiver has no room for it.
    w.send(a, "huge", bytes(10, 42));
    w.run();
    w.post(b, decline(DeclineReason::Size));
    w.run();
    assert!(w.peers[a].has(Notice::NotSentTooLargeForPeer));

    // The sender cancels while the offer is open.
    w.send(a, "cancelled", bytes(10, 42));
    w.run();
    w.post(a, RoomInput::CancelSend);
    w.run();
    assert!(w.peers[b].has(Notice::SenderAborted));
    assert!(w.peers[b].machine.incoming().is_none());

    // The receiver cancels mid-transfer.
    w.peers[b].auto_accept = true;
    let discarded_before = w.peers[b].discarded;
    w.send(a, "stopped", bytes(2_000_000, 42));
    w.run_limit(200);
    assert_eq!(incoming_phase(&w, b), Some("receiving"));
    w.post(b, RoomInput::CancelReceive);
    w.run();
    assert!(w.peers[a].has_detail(Notice::ReceiverAborted, "user"));
    assert_eq!(w.peers[b].discarded, discarded_before + 1);
    assert!(w.peers[b].received.is_empty());
    assert!(w.peers[a].machine.outgoing().is_none());
    assert!(w.peers[b].committed.is_empty());

    // Both ends are usable afterwards.
    w.send(a, "ok", bytes(40_000, 42));
    w.run();
    assert_eq!(w.peers[b].committed.len(), 1);
}

#[test]
fn offers_cross_in_both_directions_at_once() {
    let (mut w, a, b) = plain();
    w.peers[a].auto_accept = false;
    w.peers[b].auto_accept = false;
    w.send(a, "first", bytes(10, 1));
    w.run();
    // b offers to a while a's own offer is open: an outgoing transfer does not make a busy.
    w.send(b, "second", bytes(10, 2));
    w.run();
    assert_eq!(incoming_phase(&w, a), Some("offered"));
    assert_eq!(incoming_phase(&w, b), Some("offered"));
    assert!(!w.peers[a].has(Notice::DeclinedBusy));
}

#[test]
fn a_failed_write_aborts_with_the_disk_reason_and_deletes_the_partial_file() {
    let (mut w, a, b) = plain();
    w.peers[b].fail_writes = true;
    w.send(a, "f", bytes(100_000, 42));
    w.run();
    assert!(w.peers[a].has_detail(Notice::ReceiverAborted, "disk"));
    assert!(w.peers[b].committed.is_empty());
    assert_eq!(w.peers[b].discarded, 1);
    assert!(w.peers[b].received.is_empty());
}

#[test]
fn a_file_that_changes_while_it_is_sent_is_aborted_with_the_disk_reason() {
    let (mut w, a, b) = plain();
    w.peers[b].auto_accept = false;
    w.send(a, "f", bytes(50_000, 42));
    w.run();
    w.peers[a].source = bytes(20_000, 42); // truncated before the receiver accepts
    w.post(b, RoomInput::AcceptIncoming);
    w.run();
    assert!(w.peers[a].has(Notice::SendAborted));
    assert!(w.peers[b].has_detail(Notice::SenderAborted, "disk"));
    assert!(w.peers[b].committed.is_empty());
    assert!(w.peers[b].received.is_empty());
    assert!(w.peers[a].machine.can_send());
}

#[test]
fn no_answer_to_an_offer_times_out_after_five_minutes() {
    let (mut w, a, b) = plain();
    w.peers[b].auto_accept = false;
    w.send(a, "f", bytes(10, 42));
    w.run();
    w.advance(299_000);
    assert_eq!(
        w.peers[a].machine.outgoing().map(|t| t.phase),
        Some("offered")
    );
    w.advance(2_000);
    assert!(w.peers[a].machine.outgoing().is_none());
    assert!(w.peers[a].has(Notice::SendAborted));
    assert!(w.peers[b].has_detail(Notice::SenderAborted, "timeout"));
    assert!(w.peers[a].machine.can_send());
}

#[test]
fn frames_replayed_by_the_relay_are_refused_and_change_nothing() {
    let (mut w, a, b) = on_relay();
    w.send(a, "f", bytes(40_000, 42));
    w.run();
    assert_eq!(w.peers[b].committed.len(), 1);
    let sb = w.socket_of(b);
    let before = w.peers[b].notices.len();
    // Everything a sent, delivered to b a second time.
    for f in w.peers[a].frame_bytes() {
        w.post(
            b,
            RoomInput::Frame {
                channel: ChannelRef {
                    kind: ChannelKind::WsRelay,
                    id: sb,
                },
                bytes: Bytes(f),
            },
        );
    }
    w.run();
    assert_eq!(w.peers[b].committed.len(), 1);
    w.peers[b].ready_on(Transport::WsRelay);
    assert!(
        w.peers[b].notices[before..]
            .iter()
            .all(|n| n.notice != Notice::IncomingOffer && n.notice != Notice::KeyMismatch)
    );
    // A frame reflected back to its sender fails authentication and is refused.
    let sa = w.socket_of(a);
    let last = w.peers[a].frame_bytes().pop().unwrap();
    w.post(
        a,
        RoomInput::Frame {
            channel: ChannelRef {
                kind: ChannelKind::WsRelay,
                id: sa,
            },
            bytes: Bytes(last),
        },
    );
    w.run();
    w.peers[a].ready_on(Transport::WsRelay);
}

#[test]
fn a_sender_that_ignores_the_credit_window_is_aborted_once() {
    let (mut w, a, b) = plain();
    w.peers[b].hold_writes = true;
    w.send(a, "f", bytes(400 * 16_000, 42));
    w.run();
    // The honest sender stopped at its window: the first write is still pending.
    assert_eq!(incoming_phase(&w, b), Some("receiving"));
    let honest = w.peers[a]
        .frames()
        .iter()
        .filter(|e| {
            matches!(
                e,
                RoomEffect::SendFrame {
                    notify_token: Some(_),
                    ..
                }
            )
        })
        .count();
    assert_eq!(honest as u64, TX_WINDOW);

    // A sender that keeps going fills the receiver's queue: frames beyond 256 are dropped.
    let extra = w.peers[a].frame_bytes().pop().unwrap();
    let pc = w.peers[b].pc.unwrap();
    for _ in 0..50 {
        w.post(
            b,
            RoomInput::Frame {
                channel: ChannelRef {
                    kind: ChannelKind::DataChannel,
                    id: pc,
                },
                bytes: Bytes(extra.clone()),
            },
        );
    }
    w.run();
    w.peers[b].hold_writes = false;
    let held = w.peers[b].held_write.unwrap();
    w.post(b, RoomInput::ChunkWritten { transfer: held });
    w.run();
    assert_eq!(w.peers[b].count(Notice::ReceiveAborted), 1);
    assert!(w.peers[a].has_detail(Notice::ReceiverAborted, "integrity"));
    assert!(w.peers[b].committed.is_empty());
    assert!(w.peers[b].machine.incoming().is_none());
    // Both ends recover.
    w.send(a, "g", bytes(1000, 42));
    w.run();
    assert_eq!(w.peers[b].committed.len(), 1);
}

#[test]
fn garbage_never_panics_and_never_produces_a_file() {
    let mut rng = Rng::new(7);
    let (mut w, a, b) = on_relay();
    w.send(a, "f", bytes(100_000, 42));
    w.run();
    let real = w.peers[a].frame_bytes();
    let sb = w.socket_of(b);
    for i in 0..20_000 {
        let garbage = match rng.below(4) {
            0 => {
                let n = rng.below(120);
                rng.bytes(n)
            }
            1 => {
                let mut f = real[rng.below(real.len())].clone();
                let at = rng.below(f.len());
                f[at] = rng.next_u64() as u8;
                f
            }
            2 => {
                let f = &real[rng.below(real.len())];
                f[..rng.below(f.len() + 1)].to_vec()
            }
            _ => {
                let n = 49 + rng.below(30);
                let mut f = rng.bytes(n);
                f[0] = 0x20 + rng.below(3) as u8;
                f
            }
        };
        w.post(
            b,
            RoomInput::Frame {
                channel: ChannelRef {
                    kind: ChannelKind::WsRelay,
                    id: sb,
                },
                bytes: Bytes(garbage),
            },
        );
        if i % 500 == 0 {
            w.run();
        }
    }
    w.run();
    assert_eq!(w.peers[b].committed.len(), 1);
}

#[test]
fn stale_sockets_sessions_and_transfers_are_ignored() {
    let (mut w, a, _) = plain();
    let mut effects = Vec::new();
    for input in [
        RoomInput::SignalingOpened { socket: 99 },
        RoomInput::Server {
            socket: 99,
            msg: ServerMessage::PeerLeft,
        },
        RoomInput::DataChannelClosed { pc: 99 },
        RoomInput::PeerConnectionState {
            pc: 99,
            state: PcState::Failed,
        },
        RoomInput::ChunkRead {
            transfer: 99,
            bytes: Bytes(vec![0]),
        },
        RoomInput::ChunkWritten { transfer: 99 },
        RoomInput::SinkCommitted { transfer: 99 },
        RoomInput::FrameSent { token: 99 },
        RoomInput::TimerFired(TimerId::RelayRetry),
        RoomInput::Frame {
            channel: ChannelRef {
                kind: ChannelKind::WsRelay,
                id: 99,
            },
            bytes: Bytes(vec![0; 60]),
        },
    ] {
        effects.extend(w.handle_raw(a, input));
    }
    assert_eq!(effects, vec![]);
    w.peers[a].ready_on(Transport::Direct);
    w.run();
}

#[test]
fn descriptions_never_show_contents_names_addresses_or_tokens() {
    let effects = [
        RoomEffect::SendFrame {
            channel: ChannelRef {
                kind: ChannelKind::WsRelay,
                id: 1,
            },
            bytes: Bytes(b"file contents".to_vec()),
            notify_token: None,
        },
        RoomEffect::Notify(RoomEvent {
            notice: Notice::Saved,
            detail: Some("secret-name.pdf".into()),
        }),
        RoomEffect::ApplyRemoteSdp {
            pc: 1,
            kind: SdpKind::Offer,
            sdp: "c=IN IP4 192.168.1.2".into(),
        },
        RoomEffect::StartWebRtc {
            pc: 1,
            initiator: true,
            ice_servers: vec![IceServer {
                urls: vec!["turn:t".into()],
                username: Some("user".into()),
                credential: Some("pass".into()),
            }],
            mode: IceMode::All,
        },
        RoomEffect::SendSignal {
            socket: 1,
            msg: ClientMessage::Join {
                room: KEY_ROOM.into(),
                token: "tok-secret".into(),
            },
        },
    ];
    let inputs = [
        RoomInput::SendFile {
            name: "secret-name.pdf".into(),
            size: 1,
            mime: String::new(),
        },
        RoomInput::SetToken("tok-secret".into()),
        RoomInput::LocalCandidate {
            pc: 1,
            candidate: "candidate:1 1 udp 1 192.168.1.2 5 typ host".into(),
            sdp_mid: None,
            sdp_mline_index: None,
        },
    ];
    let all = format!("{effects:?} {inputs:?}");
    for hidden in [
        "file contents",
        "secret-name",
        "192.168",
        "user",
        "pass",
        "tok-secret",
        &KEY_ROOM[..8],
    ] {
        assert!(!all.contains(hidden), "{hidden} in {all}");
    }
    // The machine itself shows its state only.
    let (w, a, _) = plain();
    let shown = format!("{:?}", w.peers[a].machine);
    assert!(shown.starts_with("RoomMachine(Ready("), "{shown}");
    assert!(!shown.contains(&ROOM_ID[..8]));
}

const KEY_ROOM: &str = "0123456789abcdef0123456789abcdef";

#[test]
fn only_valid_room_ids_make_a_machine() {
    assert!(
        RoomMachine::new(
            ROOM_ID,
            protocol::frame::RoomKey::new(KEY),
            NullEnv,
            LocalPolicy::default(),
            ""
        )
        .is_some()
    );
    for bad in ["", "abc", "zz23456789abcdef", &"a".repeat(65)] {
        assert!(
            RoomMachine::new(
                bad,
                protocol::frame::RoomKey::new(KEY),
                NullEnv,
                LocalPolicy::default(),
                ""
            )
            .is_none(),
            "{bad}"
        );
    }
}

struct NullEnv;

impl RoomEnv for NullEnv {
    fn now_ms(&mut self) -> i64 {
        0
    }
    fn random_bytes(&mut self, out: &mut [u8]) {
        out.fill(0);
    }
    fn jitter(&mut self) -> f64 {
        0.0
    }
}
