//! A port of Android's `RoomHarness.kt`: a fake signaling server with
//! server.js's rules, fake WebRTC, virtual time and one ordered event queue.
#![allow(dead_code)]

use std::cell::Cell;
use std::collections::{HashMap, VecDeque};
use std::rc::Rc;

use protocol::ctrl::DeclineReason;
use protocol::frame::RoomKey;
use protocol::room::*;
use protocol::signaling::{ClientMessage, ServerMessage};

pub const ROOM_ID: &str = "a1b2c3d4e5f60718293a4b5c6d7e8f90";

/// SplitMix64: deterministic, so every run of a test is the same run.
#[derive(Clone)]
pub struct Rng(u64);

impl Rng {
    pub fn new(seed: u64) -> Self {
        Self(seed ^ 0x9E37_79B9_7F4A_7C15)
    }

    pub fn next_u64(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }

    pub fn below(&mut self, n: usize) -> usize {
        (self.next_u64() % n as u64) as usize
    }

    pub fn fill(&mut self, out: &mut [u8]) {
        for b in out {
            *b = self.next_u64() as u8;
        }
    }

    pub fn bytes(&mut self, n: usize) -> Vec<u8> {
        let mut v = vec![0; n];
        self.fill(&mut v);
        v
    }
}

/// Deterministic random bytes of length `n`.
pub fn bytes(n: usize, seed: u64) -> Vec<u8> {
    Rng::new(seed).bytes(n)
}

pub struct TestEnv {
    now: Rc<Cell<i64>>,
    rng: Rng,
}

impl RoomEnv for TestEnv {
    fn now_ms(&mut self) -> i64 {
        self.now.get()
    }
    fn random_bytes(&mut self, out: &mut [u8]) {
        self.rng.fill(out);
    }
    fn jitter(&mut self) -> f64 {
        0.5
    }
}

pub type Machine = RoomMachine<TestEnv>;

pub struct Conn {
    pub peer: usize,
    pub socket: u64,
    pub joined: bool,
    pub pro: bool,
}

pub type Tamper = Box<dyn FnMut(&[u8]) -> Vec<u8>>;

/// The parts of server.js a room touches, with the same rules: two peers per
/// room, `ready` on pairing, sanitized forwarding, the relay switch, the
/// room's relay budget counted on every binary frame, `peer-left` on leaving.
pub struct FakeServer {
    pub cap: u64,
    pub min_remaining: u64,
    pub conns: Vec<Conn>,
    pub relay_active: bool,
    pub relay_bytes: u64,
    pub limit_notified: bool,
    /// MAX_RELAY_ROOMS reached elsewhere.
    pub relay_full: bool,
    pub reject_upgrades: Option<CloseCause>,
    pub turn: bool,
    pub upgrades: usize,
    pub fallback_requests: usize,
    pub candidates: Vec<String>,
    pub dropped_over_cap: usize,
    /// Rewrites relayed frames, as a server that has the link could.
    pub tamper: Option<Tamper>,
}

type Queue = VecDeque<(usize, RoomInput)>;

impl FakeServer {
    fn new() -> Self {
        Self {
            cap: 50 * 1024 * 1024,
            min_remaining: 4096,
            conns: Vec::new(),
            relay_active: false,
            relay_bytes: 0,
            limit_notified: false,
            relay_full: false,
            reject_upgrades: None,
            turn: false,
            upgrades: 0,
            fallback_requests: 0,
            candidates: Vec::new(),
            dropped_over_cap: 0,
            tamper: None,
        }
    }

    fn room(&self) -> Vec<usize> {
        (0..self.conns.len())
            .filter(|&i| self.conns[i].joined)
            .collect()
    }

    fn other(&self, c: usize) -> Option<usize> {
        self.room().into_iter().find(|&i| i != c)
    }

    fn send(&self, q: &mut Queue, c: usize, json: &str) {
        let msg =
            ServerMessage::parse(json).unwrap_or_else(|| panic!("server sent unparsable {json}"));
        q.push_back((
            self.conns[c].peer,
            RoomInput::Server {
                socket: self.conns[c].socket,
                msg,
            },
        ));
    }

    fn room_cap(&self) -> u64 {
        if self.room().iter().any(|&i| self.conns[i].pro) {
            self.cap * 10
        } else {
            self.cap
        }
    }

    pub fn find(&self, peer: usize, socket: u64) -> Option<usize> {
        self.conns
            .iter()
            .position(|c| c.peer == peer && c.socket == socket)
    }

    /// The connection of `peer`, which must have exactly one.
    pub fn conn_of(&self, peer: usize) -> usize {
        self.conns
            .iter()
            .position(|c| c.peer == peer)
            .expect("peer is connected")
    }

    fn connect(&mut self, q: &mut Queue, peer: usize, socket: u64) {
        self.upgrades += 1;
        if let Some(cause) = self.reject_upgrades {
            q.push_back((peer, RoomInput::SignalingClosed { socket, cause }));
            return;
        }
        self.conns.push(Conn {
            peer,
            socket,
            joined: false,
            pro: false,
        });
        q.push_back((peer, RoomInput::SignalingOpened { socket }));
    }

    /// The client closed the socket, or the server drops it (`notify_client`).
    pub fn disconnect(&mut self, q: &mut Queue, c: usize, notify_client: bool) {
        if c >= self.conns.len() {
            return;
        }
        if self.conns[c].joined {
            self.relay_active = false;
            if let Some(o) = self.other(c) {
                self.send(q, o, r#"{"type":"peer-left"}"#);
            }
        }
        let conn = self.conns.remove(c);
        if conn.joined && self.room().is_empty() {
            self.relay_bytes = 0;
            self.limit_notified = false;
        }
        if notify_client {
            q.push_back((
                conn.peer,
                RoomInput::SignalingClosed {
                    socket: conn.socket,
                    cause: CloseCause::Closed(1006),
                },
            ));
        }
    }

    fn on_text(&mut self, q: &mut Queue, c: usize, msg: &ClientMessage) {
        if let ClientMessage::Join { token, .. } = msg {
            if self.conns[c].joined {
                return;
            }
            if self.room().len() >= 2 {
                self.send(q, c, r#"{"type":"full"}"#);
                return;
            }
            self.conns[c].joined = true;
            self.conns[c].pro = token == "pro";
            let peers = self.room();
            if peers.len() != 2 {
                return;
            }
            self.relay_active = false;
            self.limit_notified = false;
            let room_cap = self.room_cap();
            let turn_on = peers.iter().any(|&i| self.conns[i].pro) && self.turn;
            let ice = if turn_on {
                r#"[{"urls":"stun:turn.test:3478"},{"urls":["turn:turn.test:3478?transport=udp","turn:turn.test:3478?transport=tcp"],"username":"u","credential":"c"}]"#
            } else {
                r#"[{"urls":"stun:turn.test:3478"}]"#
            };
            let remaining = room_cap.saturating_sub(self.relay_bytes);
            for p in peers {
                let json = format!(
                    r#"{{"type":"ready","initiator":{},"iceServers":{ice},"turnEnabled":{turn_on},"relayEnabled":{turn_on},"wsRelayCap":{room_cap},"wsRelayRemaining":{remaining}}}"#,
                    p == c
                );
                self.send(q, p, &json);
            }
            return;
        }
        let Some(peer) = self.other(c) else {
            return;
        };
        if self.room().len() != 2 {
            return;
        }
        match msg {
            ClientMessage::Candidate { candidate, .. } => self.candidates.push(candidate.clone()),
            ClientMessage::WsFallback => {
                self.fallback_requests += 1;
                if !self.relay_active {
                    if self.room_cap().saturating_sub(self.relay_bytes) < self.min_remaining {
                        self.send(q, peer, &msg.to_json());
                        self.notify_limit(q);
                        return;
                    }
                    if self.relay_full {
                        self.send(q, c, r#"{"type":"error","reason":"relay-busy"}"#);
                        return;
                    }
                    self.relay_active = true;
                }
            }
            _ => {}
        }
        self.send(q, peer, &msg.to_json());
    }

    fn notify_limit(&mut self, q: &mut Queue) {
        if self.limit_notified {
            return;
        }
        self.limit_notified = true;
        for p in self.room() {
            self.send(q, p, r#"{"type":"error","reason":"relay-limit-exceeded"}"#);
        }
    }

    fn on_binary(&mut self, q: &mut Queue, c: usize, bytes: &[u8]) {
        let Some(peer) = self.other(c) else {
            return;
        };
        if !self.relay_active {
            return;
        }
        if self.relay_bytes + bytes.len() as u64 > self.room_cap() {
            self.dropped_over_cap += 1;
            self.notify_limit(q);
            return;
        }
        self.relay_bytes += bytes.len() as u64;
        let forwarded = match self.tamper.as_mut() {
            Some(t) => t(bytes),
            None => bytes.to_vec(),
        };
        let channel = ChannelRef {
            kind: ChannelKind::WsRelay,
            id: self.conns[peer].socket,
        };
        q.push_back((
            self.conns[peer].peer,
            RoomInput::Frame {
                channel,
                bytes: Bytes(forwarded),
            },
        ));
    }

    /// RELAY_IDLE_MS passed without a relayed frame.
    pub fn expire_idle_relay(&mut self, q: &mut Queue) {
        self.relay_active = false;
        for p in self.room() {
            self.send(q, p, r#"{"type":"error","reason":"relay-idle"}"#);
        }
    }
}

pub struct Peer {
    pub name: &'static str,
    pub machine: Machine,
    pub timers: HashMap<TimerId, i64>,
    pub notices: Vec<RoomEvent>,
    pub effects: Vec<RoomEffect>,
    pub auto_accept: bool,
    /// The file being sent.
    pub source: Vec<u8>,
    /// Incoming file contents by transfer token.
    pub received: HashMap<u64, Vec<u8>>,
    pub committed: Vec<Vec<u8>>,
    pub discarded: usize,
    /// Fails the next write, as a full disk would.
    pub fail_writes: bool,
    /// Leaves a write unanswered, as a slow disk would, until the test answers it.
    pub hold_writes: bool,
    pub held_write: Option<u64>,
    pub chat_received: Vec<String>,
    pub chat_delivered: Vec<u64>,
    pub chat_failed: Vec<(u64, ChatFailure)>,
    pub pc: Option<u64>,
}

impl Peer {
    pub fn state(&self) -> RoomState {
        self.machine.state()
    }

    pub fn has(&self, notice: Notice) -> bool {
        self.notices.iter().any(|n| n.notice == notice)
    }

    pub fn count(&self, notice: Notice) -> usize {
        self.notices.iter().filter(|n| n.notice == notice).count()
    }

    pub fn has_detail(&self, notice: Notice, detail: &str) -> bool {
        self.notices
            .iter()
            .any(|n| n.notice == notice && n.detail.as_deref() == Some(detail))
    }

    pub fn frames(&self) -> Vec<&RoomEffect> {
        self.effects
            .iter()
            .filter(|e| matches!(e, RoomEffect::SendFrame { .. }))
            .collect()
    }

    pub fn frame_bytes(&self) -> Vec<Vec<u8>> {
        self.effects
            .iter()
            .filter_map(|e| match e {
                RoomEffect::SendFrame { bytes, .. } => Some(bytes.0.clone()),
                _ => None,
            })
            .collect()
    }

    pub fn signals(&self) -> Vec<&ClientMessage> {
        self.effects
            .iter()
            .filter_map(|e| match e {
                RoomEffect::SendSignal { msg, .. } => Some(msg),
                _ => None,
            })
            .collect()
    }

    pub fn web_rtc_starts(&self) -> Vec<&RoomEffect> {
        self.effects
            .iter()
            .filter(|e| matches!(e, RoomEffect::StartWebRtc { .. }))
            .collect()
    }

    pub fn last_reconnect_delay(&self) -> i64 {
        self.effects
            .iter()
            .rev()
            .find_map(|e| match e {
                RoomEffect::ArmTimer {
                    id: TimerId::Reconnect,
                    delay_ms,
                } => Some(*delay_ms),
                _ => None,
            })
            .expect("a reconnect was armed")
    }

    pub fn ready(&self) -> Ready {
        match self.state() {
            RoomState::Ready(r) => r,
            other => panic!("{}: {other:?}", self.name),
        }
    }

    pub fn ready_on(&self, transport: Transport) -> Ready {
        let r = self.ready();
        assert_eq!(r.transport, transport, "{}", self.name);
        r
    }
}

/// A world with one server, any number of peers, virtual time and one ordered event queue.
pub struct World {
    pub now: Rc<Cell<i64>>,
    pub server: FakeServer,
    pub peers: Vec<Peer>,
    pub queue: Queue,
    seeds: u64,
    /// Fake WebRTC: whether a started session ever opens its DataChannel.
    pub web_rtc_connects: bool,
    /// The fake DataChannel between the two current WebRTC sessions, if it is up.
    pub link: Option<((usize, u64), (usize, u64))>,
}

impl World {
    pub fn new(seed: u64) -> Self {
        Self {
            now: Rc::new(Cell::new(1_000_000)),
            server: FakeServer::new(),
            peers: Vec::new(),
            queue: VecDeque::new(),
            seeds: seed,
            web_rtc_connects: true,
            link: None,
        }
    }

    pub fn now(&self) -> i64 {
        self.now.get()
    }

    pub fn peer(
        &mut self,
        name: &'static str,
        key: [u8; 32],
        policy: LocalPolicy,
        token: &str,
    ) -> usize {
        let env = TestEnv {
            now: self.now.clone(),
            rng: Rng::new(self.seeds),
        };
        self.seeds += 1;
        let machine = RoomMachine::new(ROOM_ID, RoomKey::new(key), env, policy, token)
            .expect("valid room ID");
        self.peers.push(Peer {
            name,
            machine,
            timers: HashMap::new(),
            notices: Vec::new(),
            effects: Vec::new(),
            auto_accept: true,
            source: Vec::new(),
            received: HashMap::new(),
            committed: Vec::new(),
            discarded: 0,
            fail_writes: false,
            hold_writes: false,
            held_write: None,
            chat_received: Vec::new(),
            chat_delivered: Vec::new(),
            chat_failed: Vec::new(),
            pc: None,
        });
        self.peers.len() - 1
    }

    pub fn post(&mut self, peer: usize, input: RoomInput) {
        self.queue.push_back((peer, input));
    }

    pub fn start(&mut self, p: usize) {
        let effects = self.peers[p].machine.start();
        self.apply(p, effects);
    }

    /// Feeds one input straight to the machine and returns its effects without carrying them out.
    pub fn handle_raw(&mut self, p: usize, input: RoomInput) -> Vec<RoomEffect> {
        self.peers[p].machine.handle(input)
    }

    pub fn send(&mut self, p: usize, name: &str, data: Vec<u8>) {
        let size = data.len() as u64;
        self.peers[p].source = data;
        self.post(
            p,
            RoomInput::SendFile {
                name: name.into(),
                size,
                mime: "application/octet-stream".into(),
            },
        );
    }

    pub fn chat(&mut self, p: usize, local_id: u64, text: &str) {
        self.post(
            p,
            RoomInput::SendChat {
                local_id,
                text: text.into(),
            },
        );
    }

    /// Runs until nothing is queued (timers do not fire by themselves), or for at most `limit` inputs.
    pub fn run_limit(&mut self, limit: usize) {
        let mut steps = 0;
        while steps < limit {
            let Some((p, input)) = self.queue.pop_front() else {
                break;
            };
            let effects = self.peers[p].machine.handle(input);
            self.apply(p, effects);
            steps += 1;
            assert!(steps < 2_000_000, "the room does not settle");
        }
    }

    pub fn run(&mut self) {
        self.run_limit(usize::MAX);
    }

    /// Advances virtual time, firing timers as they come due.
    pub fn advance(&mut self, ms: i64) {
        let end = self.now() + ms;
        loop {
            self.run();
            let next = self
                .peers
                .iter()
                .enumerate()
                .flat_map(|(i, p)| p.timers.iter().map(move |(id, at)| (*at, i, *id)))
                .filter(|(at, _, _)| *at <= end)
                .min();
            let Some((at, p, id)) = next else {
                break;
            };
            self.now.set(self.now().max(at));
            self.peers[p].timers.remove(&id);
            self.post(p, RoomInput::TimerFired(id));
        }
        self.now.set(end);
        self.run();
    }

    /// The server drops `peer`'s connection.
    pub fn drop_conn(&mut self, peer: usize, notify_client: bool) {
        let c = self.server.conn_of(peer);
        self.server.disconnect(&mut self.queue, c, notify_client);
    }

    pub fn socket_of(&self, peer: usize) -> u64 {
        self.server.conns[self.server.conn_of(peer)].socket
    }

    pub fn expire_idle_relay(&mut self) {
        self.server.expire_idle_relay(&mut self.queue);
    }

    pub fn apply(&mut self, p: usize, list: Vec<RoomEffect>) {
        self.peers[p].effects.extend(list.iter().cloned());
        for e in list {
            match e {
                RoomEffect::OpenSignaling { socket } => {
                    self.server.connect(&mut self.queue, p, socket)
                }
                RoomEffect::CloseSignaling { socket } => {
                    if let Some(c) = self.server.find(p, socket) {
                        self.server.disconnect(&mut self.queue, c, false);
                    }
                }
                RoomEffect::SendSignal { socket, msg } => {
                    if let Some(c) = self.server.find(p, socket) {
                        self.server.on_text(&mut self.queue, c, &msg);
                    }
                }
                RoomEffect::SendFrame {
                    channel,
                    bytes,
                    notify_token,
                } => {
                    if channel.kind == ChannelKind::WsRelay {
                        if let Some(c) = self.server.find(p, channel.id) {
                            self.server.on_binary(&mut self.queue, c, &bytes);
                        }
                    } else {
                        let me = (p, channel.id);
                        let other = match self.link {
                            Some((a, b)) if a == me => Some(b),
                            Some((a, b)) if b == me => Some(a),
                            _ => None,
                        };
                        if let Some((peer, pc)) = other {
                            self.post(
                                peer,
                                RoomInput::Frame {
                                    channel: ChannelRef {
                                        kind: ChannelKind::DataChannel,
                                        id: pc,
                                    },
                                    bytes,
                                },
                            );
                        }
                    }
                    if let Some(token) = notify_token {
                        self.post(p, RoomInput::FrameSent { token });
                    }
                }
                RoomEffect::StartWebRtc {
                    pc,
                    initiator,
                    ice_servers,
                    ..
                } => {
                    self.peers[p].pc = Some(pc);
                    // A host candidate and, with TURN, a relay candidate, as libwebrtc would report them.
                    let host = format!(
                        "candidate:1 1 udp 2122260223 192.168.1.{} 5000 typ host",
                        10 + p
                    );
                    self.post(
                        p,
                        RoomInput::LocalCandidate {
                            pc,
                            candidate: host.into(),
                            sdp_mid: Some("0".into()),
                            sdp_mline_index: Some(0),
                        },
                    );
                    if ice_servers
                        .iter()
                        .any(|s| s.urls.iter().any(|u| u.starts_with("turn:")))
                    {
                        let relay = "candidate:3 1 udp 41885439 198.51.100.9 49200 typ relay raddr 203.0.113.7 rport 61000";
                        self.post(
                            p,
                            RoomInput::LocalCandidate {
                                pc,
                                candidate: relay.into(),
                                sdp_mid: Some("0".into()),
                                sdp_mline_index: Some(0),
                            },
                        );
                    }
                    if initiator {
                        let sdp = "v=0\r\na=candidate:1 1 udp 1 192.168.1.2 1 typ host\r\ns=offer";
                        self.post(
                            p,
                            RoomInput::LocalSdp {
                                pc,
                                kind: SdpKind::Offer,
                                sdp: sdp.into(),
                            },
                        );
                    }
                }
                RoomEffect::ApplyRemoteSdp { pc, kind, .. } => {
                    if kind == SdpKind::Offer {
                        self.post(
                            p,
                            RoomInput::LocalSdp {
                                pc,
                                kind: SdpKind::Answer,
                                sdp: "v=0\r\ns=answer".into(),
                            },
                        );
                    } else if self.web_rtc_connects {
                        // The answer reached the initiator: the channel opens on both sides.
                        let other = (0..self.peers.len())
                            .find(|&i| i != p && self.peers[i].pc.is_some())
                            .expect("a peer with a session");
                        let other_pc = self.peers[other].pc.unwrap();
                        self.link = Some(((p, pc), (other, other_pc)));
                        for (peer, id) in [(p, pc), (other, other_pc)] {
                            self.post(
                                peer,
                                RoomInput::PeerConnectionState {
                                    pc: id,
                                    state: PcState::Connected,
                                },
                            );
                            self.post(peer, RoomInput::DataChannelOpened { pc: id });
                        }
                    }
                }
                RoomEffect::AddRemoteCandidate { .. } => {}
                RoomEffect::CloseWebRtc { pc } => {
                    if let Some((a, b)) = self.link
                        && (a == (p, pc) || b == (p, pc))
                    {
                        let (other, id) = if a.0 == p { b } else { a };
                        self.link = None;
                        self.post(other, RoomInput::DataChannelClosed { pc: id });
                    }
                    if self.peers[p].pc == Some(pc) {
                        self.peers[p].pc = None;
                    }
                }
                RoomEffect::ArmTimer { id, delay_ms } => {
                    let at = self.now() + delay_ms;
                    self.peers[p].timers.insert(id, at);
                }
                RoomEffect::CancelTimer(id) => {
                    self.peers[p].timers.remove(&id);
                }
                RoomEffect::ReadChunk {
                    transfer,
                    offset,
                    length,
                } => {
                    // Like a real file: a read past the end comes back short.
                    let source = &self.peers[p].source;
                    let from = (offset as usize).min(source.len());
                    let to = source.len().min(from + length);
                    let chunk = source[from..to].to_vec();
                    self.post(
                        p,
                        RoomInput::ChunkRead {
                            transfer,
                            bytes: Bytes(chunk),
                        },
                    );
                }
                RoomEffect::WriteChunk { transfer, bytes } => {
                    let peer = &mut self.peers[p];
                    if peer.fail_writes {
                        self.post(p, RoomInput::SinkFailed { transfer });
                    } else if peer.hold_writes {
                        peer.held_write = Some(transfer);
                    } else {
                        peer.received
                            .entry(transfer)
                            .or_default()
                            .extend_from_slice(&bytes);
                        self.post(p, RoomInput::ChunkWritten { transfer });
                    }
                }
                RoomEffect::CommitSink { transfer } => {
                    let peer = &mut self.peers[p];
                    let data = peer.received.remove(&transfer).unwrap_or_default();
                    peer.committed.push(data);
                    self.post(p, RoomInput::SinkCommitted { transfer });
                }
                RoomEffect::DiscardSink { transfer } => {
                    let peer = &mut self.peers[p];
                    peer.received.remove(&transfer);
                    peer.discarded += 1;
                }
                RoomEffect::ChatReceived { text } => self.peers[p].chat_received.push(text.0),
                RoomEffect::ChatDelivered { local_id } => {
                    self.peers[p].chat_delivered.push(local_id)
                }
                RoomEffect::ChatFailed { local_id, reason } => {
                    self.peers[p].chat_failed.push((local_id, reason))
                }
                RoomEffect::Notify(event) => {
                    let offer = event.notice == Notice::IncomingOffer;
                    self.peers[p].notices.push(event);
                    if offer && self.peers[p].auto_accept {
                        self.post(p, RoomInput::AcceptIncoming);
                    }
                }
            }
        }
    }
}

/// Two peers on the same key: the first joins, then the second.
pub fn pair_with(
    key: [u8; 32],
    a: LocalPolicy,
    b: LocalPolicy,
    seed: u64,
    setup: impl FnOnce(&mut World),
) -> (World, usize, usize) {
    let mut world = World::new(seed);
    setup(&mut world);
    let first = world.peer("a", key, a, "");
    let second = world.peer("b", key, b, "");
    world.start(first);
    world.run();
    world.start(second);
    world.run();
    (world, first, second)
}

pub fn relay_policy() -> LocalPolicy {
    LocalPolicy {
        force_ws_relay: true,
        ..LocalPolicy::default()
    }
}

pub fn decline(reason: DeclineReason) -> RoomInput {
    RoomInput::DeclineIncoming(reason)
}
