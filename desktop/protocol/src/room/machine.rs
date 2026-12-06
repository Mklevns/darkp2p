//! One room, from joining to leaving: signaling, transport choice, the key
//! handshake and both transfer directions.
//!
//! A port of Android's `RoomMachine.kt`, which is itself a port of the web
//! client's inline script, with the same fields and handlers in the same order
//! so the three can be read side by side. It is a pure state machine: it does
//! no I/O and reads no clock or random source of its own (see [`RoomEnv`]).
//! The host feeds it [`RoomInput`]s one at a time and carries out the
//! [`RoomEffect`]s it returns, in order. That single ordered stream stands in
//! for the page's event loop and its three promise queues (signaling, inbound
//! frames, outbound frames).
//!
//! Differences from the page, all local (the wire is unchanged), as on Android:
//!  - Hide My IP without TURN uses the WebSocket relay instead of blocking.
//!  - A tunnel that fails after it was up waits for a manual reconnect, or for
//!    the peer to ask for the relay, instead of falling back by itself.
//!  - ICE candidates are capped below the server's per-pairing limit.
//!  - A refused WebSocket upgrade with status 403 (wrong Origin) is not retried.

use std::collections::{HashSet, VecDeque};
use std::sync::Arc;

use zeroize::Zeroizing;

use super::types::*;
use crate::backoff::reconnect_delay;
use crate::budget::RelayBudget;
use crate::bytes;
use crate::candidates::{self, IceMode, MAX_CANDIDATES_PER_PAIRING};
use crate::constants::*;
use crate::ctrl::{self, AbortReason, Ctrl, DeclineReason, ProtocolError, capabilities, chat};
use crate::frame::{
    self, AeadKey, FrameError, FrameType, MAX_SEQ, Role, RoomKey, SessionNonces, TransferId,
    TransferKeyCache,
};
use crate::json::JsonObject;
use crate::sas::{self, SafetyNumber};
use crate::signaling::{self, ClientMessage, IceServer, ServerMessage};
use crate::transfers::{Reply, RxPhase, RxStateMachine, Timeout, TxConfig, TxPhase, TxWindow};

/// Time and randomness, which the machine never takes for itself.
pub trait RoomEnv {
    /// Milliseconds on a clock that never goes back.
    fn now_ms(&mut self) -> i64;
    /// Cryptographically secure random bytes: nonces, transfer IDs and IVs.
    fn random_bytes(&mut self, out: &mut [u8]);
    /// In [0, 1): spreads reconnects.
    fn jitter(&mut self) -> f64;
}

/// Public addresses kept per side and pairing; the peer chooses what it sends.
const MAX_REFLEXIVE_ADDRESSES: usize = 16;
const DEFAULT_STUN: &str = "stun:stun.l.google.com:19302";

type Secret32 = Zeroizing<[u8; 32]>;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Handshake {
    Idle,
    Pending,
    Ok,
    Mismatch,
    Outdated,
    SasFailed,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Mode {
    WebRtc,
    Ws,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Blocked {
    RoomFull,
    TunnelClosed,
    RelayClosed,
}

struct Tx {
    token: u64,
    id: TransferId,
    name: String,
    size: u64,
    channel: ChannelRef,
    key: Arc<AeadKey>,
    window: TxWindow,
    read_outstanding: bool,
    awaiting_flush: bool,
}

struct Rx {
    token: u64,
    id: TransferId,
    key: Arc<AeadKey>,
    machine: RxStateMachine,
    pending_ack: Option<u64>,
    committed: bool,
}

enum Inbound {
    Frame(Vec<u8>),
    /// The sender ignored the credit window.
    Overflow,
}

/// Why a received frame was not used.
enum Refusal {
    Frame(FrameError),
    Protocol(ProtocolError),
}

impl From<FrameError> for Refusal {
    fn from(e: FrameError) -> Self {
        Refusal::Frame(e)
    }
}

impl From<ProtocolError> for Refusal {
    fn from(e: ProtocolError) -> Self {
        Refusal::Protocol(e)
    }
}

/// Transfer IDs remembered up to a cap; the oldest is forgotten first.
struct RecentIds {
    max: usize,
    ids: VecDeque<TransferId>,
}

impl RecentIds {
    fn new(max: usize) -> Self {
        Self {
            max,
            ids: VecDeque::new(),
        }
    }

    fn contains(&self, id: &TransferId) -> bool {
        self.ids.contains(id)
    }

    fn insert(&mut self, id: TransferId) {
        if self.contains(&id) {
            return;
        }
        self.ids.push_back(id);
        while self.ids.len() > self.max {
            self.ids.pop_front();
        }
    }
}

/// One room. See the module documentation.
pub struct RoomMachine<E: RoomEnv> {
    room_id: String,
    room_key: RoomKey,
    env: E,
    out: Vec<RoomEffect>,

    policy: LocalPolicy,
    token: Zeroizing<String>,

    // ---- Signaling ----
    socket: Option<u64>,
    socket_open: bool,
    socket_counter: u64,
    ws_attempt: u32,
    /// Set when an established signaling connection drops.
    signaling_lost: bool,
    full_retry_until: i64,
    rejoining: bool,
    fatal: Option<FatalReason>,
    started: bool,

    // ---- Pairing and session ----
    my_role: Option<Role>,
    peer_role: Option<Role>,
    handshake: Handshake,
    my_nonce: Option<Secret32>,
    peer_nonce: Option<Secret32>,
    session: Option<TransferKeyCache>,
    session_unconfirmed: bool,

    // ---- Safety number (see `sas`) ----
    /// Committed to in our current hello.
    my_sas_nonce: Option<Secret32>,
    /// Each nonce is revealed at most once.
    my_sas_revealed: bool,
    /// From the peer's current hello.
    peer_sas_commit: Option<[u8; sas::COMMIT_LEN]>,
    /// Our nonce revealed for the current session.
    session_sas_nonce: Option<Secret32>,
    session_peer_sas_commit: Option<[u8; sas::COMMIT_LEN]>,
    session_peer_offers_sas: bool,
    safety_number: Option<SafetyNumber>,
    /// The last number shown to this pairing.
    shown_sas: Option<String>,

    // ---- Chat (only when both peers offered it in this session's hellos) ----
    /// What our current hello said.
    offered_chat: bool,
    peer_caps: Vec<String>,
    my_chat_id: Option<TransferId>,
    my_chat_next: u64,
    peer_chat_id: Option<TransferId>,
    peer_chat_next: u64,
    /// (frame seq, host's local ID), oldest first; at most `chat::WINDOW`.
    chat_unacked: VecDeque<(u64, u64)>,

    // WebSocket relay waiting states, all cleared by reset_handshake():
    /// The server's relay was full; a retry is scheduled.
    relay_retry_armed: bool,
    relay_busy_shown: bool,
    /// The server released an idle relay; resumed on demand.
    relay_idle: bool,
    /// The room's relay budget is spent.
    relay_exhausted: bool,

    // ---- Transport ----
    mode: Mode,
    pc_counter: u64,
    pc_active: bool,
    dc_open: bool,
    dc_ever_open: bool,
    pc_disconnected: bool,
    tunnel_failed: bool,
    ice_mode: IceMode,
    route_relay: Option<bool>,
    turn_enabled: bool,
    ice_servers: Vec<IceServer>,
    relay_budget: Option<RelayBudget>,
    /// The peer left the room while its DataChannel stayed up.
    peer_away: bool,
    hide_ip_via_relay: bool,
    candidates_sent: usize,
    blocked: Option<Blocked>,

    // Public addresses in this pairing's server-reflexive candidates, ours and
    // the peer's. One in common means both are behind the same router.
    local_reflexive: HashSet<String>,
    remote_reflexive: HashSet<String>,

    // True once we've signaled an ICE candidate that reveals one of our real
    // IPs, or connected directly. It stays true for the life of this machine,
    // even if TURN or the WS relay wins later and even across re-pairings.
    local_ip_signaled: bool,

    // ---- Transfers ----
    tx: Option<Tx>,
    rx: Option<Rx>,
    transfer_counter: u64,
    /// Transfer IDs already started by the peer (hello or meta), so a relay cannot replay an earlier file.
    seen_transfer_ids: RecentIds,
    /// Transfers that already ended (either direction): their late frames are dropped quietly.
    ended_transfer_ids: RecentIds,

    /// Frames received but not yet processed; bounded by the credit window.
    inbound: VecDeque<Inbound>,
    /// A write or commit of the incoming file is in progress.
    rx_busy: bool,
    rx_pending_data: usize,
    rx_pending_ctrl: usize,
    rx_overflow_queued: bool,
}

/// Shows the room's state only: never its ID, key, nonces or token.
impl<E: RoomEnv> std::fmt::Debug for RoomMachine<E> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "RoomMachine({:?})", self.state())
    }
}

impl<E: RoomEnv> RoomMachine<E> {
    /// None unless `room_id` is 16 to 64 hex digits.
    pub fn new(
        room_id: &str,
        room_key: RoomKey,
        env: E,
        policy: LocalPolicy,
        token: &str,
    ) -> Option<Self> {
        if !(16..=64).contains(&room_id.len()) || !room_id.bytes().all(|b| b.is_ascii_hexdigit()) {
            return None;
        }
        Some(Self {
            room_id: room_id.to_owned(),
            room_key,
            env,
            out: Vec::new(),
            policy,
            token: Zeroizing::new(token.to_owned()),
            socket: None,
            socket_open: false,
            socket_counter: 0,
            ws_attempt: 0,
            signaling_lost: false,
            full_retry_until: 0,
            rejoining: false,
            fatal: None,
            started: false,
            my_role: None,
            peer_role: None,
            handshake: Handshake::Idle,
            my_nonce: None,
            peer_nonce: None,
            session: None,
            session_unconfirmed: false,
            my_sas_nonce: None,
            my_sas_revealed: false,
            peer_sas_commit: None,
            session_sas_nonce: None,
            session_peer_sas_commit: None,
            session_peer_offers_sas: false,
            safety_number: None,
            shown_sas: None,
            offered_chat: false,
            peer_caps: Vec::new(),
            my_chat_id: None,
            my_chat_next: 0,
            peer_chat_id: None,
            peer_chat_next: 0,
            chat_unacked: VecDeque::new(),
            relay_retry_armed: false,
            relay_busy_shown: false,
            relay_idle: false,
            relay_exhausted: false,
            mode: Mode::WebRtc,
            pc_counter: 0,
            pc_active: false,
            dc_open: false,
            dc_ever_open: false,
            pc_disconnected: false,
            tunnel_failed: false,
            ice_mode: IceMode::All,
            route_relay: None,
            turn_enabled: false,
            ice_servers: vec![IceServer::new(&[DEFAULT_STUN])],
            relay_budget: None,
            peer_away: false,
            hide_ip_via_relay: false,
            candidates_sent: 0,
            blocked: None,
            local_reflexive: HashSet::new(),
            remote_reflexive: HashSet::new(),
            local_ip_signaled: false,
            tx: None,
            rx: None,
            transfer_counter: 0,
            seen_transfer_ids: RecentIds::new(SEEN_TRANSFER_IDS_MAX),
            ended_transfer_ids: RecentIds::new(ENDED_TRANSFER_IDS_MAX),
            inbound: VecDeque::new(),
            rx_busy: false,
            rx_pending_data: 0,
            rx_pending_ctrl: 0,
            rx_overflow_queued: false,
        })
    }

    // ------------------------------------------------------------------
    // Host interface
    // ------------------------------------------------------------------

    /// Opens the first signaling connection.
    pub fn start(&mut self) -> Vec<RoomEffect> {
        self.run(|m| {
            if !m.started {
                m.started = true;
                m.connect_signaling();
            }
        })
    }

    pub fn handle(&mut self, input: RoomInput) -> Vec<RoomEffect> {
        self.run(|m| m.dispatch(input))
    }

    fn run(&mut self, block: impl FnOnce(&mut Self)) -> Vec<RoomEffect> {
        self.out.clear();
        block(self);
        self.drain_inbound();
        std::mem::take(&mut self.out)
    }

    fn dispatch(&mut self, input: RoomInput) {
        match input {
            RoomInput::SignalingOpened { socket } => {
                if Some(socket) == self.socket {
                    self.on_signaling_opened();
                }
            }
            RoomInput::SignalingClosed { socket, cause } => {
                if Some(socket) == self.socket {
                    self.on_signaling_closed(cause);
                }
            }
            RoomInput::Server { socket, msg } => {
                if Some(socket) == self.socket {
                    self.handle_signal(msg);
                }
            }
            RoomInput::Frame { channel, bytes } => self.enqueue_incoming_binary(channel, bytes.0),
            RoomInput::FrameSent { token } => {
                if let Some(t) = self.tx.as_mut().filter(|t| t.token == token) {
                    t.awaiting_flush = false;
                    self.advance_tx();
                }
            }
            RoomInput::LocalSdp { pc, kind, sdp } => {
                if self.is_current_pc(pc) {
                    self.on_local_sdp(kind, &sdp);
                }
            }
            RoomInput::LocalCandidate {
                pc,
                candidate,
                sdp_mid,
                sdp_mline_index,
            } => {
                if self.is_current_pc(pc) {
                    self.on_local_candidate(&candidate, sdp_mid, sdp_mline_index);
                }
            }
            RoomInput::PeerConnectionState { pc, state } => {
                if self.is_current_pc(pc) {
                    self.on_pc_state(state);
                }
            }
            RoomInput::DataChannelOpened { pc } => {
                if self.is_current_pc(pc) {
                    self.on_data_channel_opened();
                }
            }
            RoomInput::DataChannelClosed { pc } => {
                if self.is_current_pc(pc) {
                    self.on_data_channel_closed();
                }
            }
            RoomInput::SelectedRoute { pc, relay } => {
                if self.is_current_pc(pc) {
                    self.route_relay = relay;
                    // The peer now sees our address on the packets themselves.
                    if relay == Some(false) {
                        self.local_ip_signaled = true;
                    }
                }
            }
            RoomInput::WebRtcFailed { pc } => {
                if self.is_current_pc(pc) {
                    self.activate_ws_fallback(true);
                }
            }
            RoomInput::TimerFired(id) => self.on_timer(id),
            RoomInput::SendFile { name, size, mime } => self.send_file(name.0, size, &mime),
            RoomInput::CancelSend => {
                self.abort_tx(Some(AbortReason::User), Notice::SendCancelled, None)
            }
            RoomInput::AcceptIncoming => self.accept_rx(),
            RoomInput::DeclineIncoming(reason) => self.decline_rx(reason),
            RoomInput::CancelReceive => {
                self.abort_rx(AbortReason::User, Notice::ReceiveAborted, Some("cancelled"))
            }
            RoomInput::SetPolicy(policy) => self.set_policy(policy),
            RoomInput::SetToken(token) => self.token = Zeroizing::new(token.0),
            RoomInput::SendChat { local_id, text } => self.send_chat(local_id, &text),
            RoomInput::ResumeRelay => {
                if self.relay_idle {
                    self.resume_relay(true);
                }
            }
            RoomInput::Reconnect => {
                self.rejoin_room(true);
            }
            RoomInput::ChunkRead { transfer, bytes } => self.on_chunk_read(transfer, &bytes),
            RoomInput::ChunkReadFailed { transfer } => {
                if self.tx.as_ref().is_some_and(|t| t.token == transfer) {
                    self.abort_tx(
                        Some(AbortReason::Disk),
                        Notice::SendAborted,
                        Some("reading the file failed"),
                    );
                }
            }
            RoomInput::ChunkWritten { transfer } => self.on_chunk_written(transfer),
            RoomInput::SinkCommitted { transfer } => self.on_sink_committed(transfer),
            RoomInput::SinkFailed { transfer } => {
                if self.rx.as_ref().is_some_and(|r| r.token == transfer) {
                    self.rx_busy = false;
                    self.abort_rx(
                        AbortReason::Disk,
                        Notice::ReceiveAborted,
                        Some("saving the file failed"),
                    );
                }
            }
        }
    }

    /// The state to show.
    pub fn state(&self) -> RoomState {
        if let Some(reason) = self.fatal {
            return RoomState::Fatal(reason);
        }
        match self.handshake {
            Handshake::Mismatch => return RoomState::KeyMismatch,
            Handshake::Outdated => return RoomState::PeerOutdated,
            Handshake::SasFailed => return RoomState::SafetyCheckFailed,
            _ => {}
        }
        if self.relay_exhausted {
            return RoomState::RelayExhausted {
                cap_bytes: self.relay_budget.as_ref().map(RelayBudget::cap),
                can_try_direct: self.policy.web_rtc_available,
                pro_would_raise: !self.turn_enabled,
            };
        }
        if self.blocked == Some(Blocked::RoomFull) {
            return RoomState::RoomFull;
        }
        if self.relay_retry_armed {
            return RoomState::RelayBusy;
        }
        if self.relay_idle {
            return RoomState::RelayIdle;
        }
        if !self.socket_open && !self.is_direct_tunnel_up() {
            return RoomState::Connecting {
                attempt: self.ws_attempt,
                reconnecting: self.signaling_lost,
            };
        }
        if self.my_role.is_none() {
            return RoomState::WaitingForPeer;
        }
        let transport = if self.mode == Mode::Ws {
            Transport::WsRelay
        } else if self.route_relay == Some(true) || self.ice_mode == IceMode::Relay {
            Transport::Turn
        } else {
            Transport::Direct
        };
        if self.tunnel_failed {
            return RoomState::Interrupted {
                transport,
                can_reconnect: true,
            };
        }
        if self.pc_disconnected || self.blocked.is_some() {
            return RoomState::Interrupted {
                transport,
                can_reconnect: self.blocked == Some(Blocked::TunnelClosed),
            };
        }
        if self.handshake == Handshake::Ok && self.is_open(self.active_channel()) {
            let on_relay = self.mode == Mode::Ws;
            let ip = if self.local_ip_signaled {
                IpExposure::Exposed
            } else if on_relay || self.route_relay == Some(true) {
                IpExposure::Masked
            } else {
                IpExposure::Unverified
            };
            return RoomState::Ready(Ready {
                transport,
                ip,
                relay_cap: self
                    .relay_budget
                    .as_ref()
                    .filter(|_| on_relay)
                    .map(RelayBudget::cap),
                relay_remaining: self
                    .relay_budget
                    .as_ref()
                    .filter(|_| on_relay)
                    .map(RelayBudget::remaining),
                peer_signaling_away: self.peer_away,
                hide_ip_via_relay: self.hide_ip_via_relay && on_relay,
                chat: self.chat_enabled(),
                relayed_on_same_network: transport != Transport::Direct
                    && self
                        .local_reflexive
                        .iter()
                        .any(|a| self.remote_reflexive.contains(a)),
                safety_number: self.safety_number.clone(),
            });
        }
        if self.handshake == Handshake::Pending {
            return RoomState::Verifying {
                transport,
                unconfirmed: self.session_unconfirmed,
            };
        }
        RoomState::Negotiating {
            mode: self.ice_mode,
        }
    }

    /// A file can be offered only now: the peer's key is verified and nothing is being sent.
    pub fn can_send(&self) -> bool {
        self.handshake == Handshake::Ok
            && self.tx.is_none()
            && self.is_open(self.active_channel())
            && self.session.is_some()
    }

    pub fn outgoing(&self) -> Option<TransferProgress> {
        self.tx.as_ref().map(|t| TransferProgress {
            transfer: t.token,
            name: t.name.clone(),
            size: t.size,
            bytes_done: t.size.min(t.window.data_sent().saturating_mul(CHUNK_SIZE)),
            phase: t.window.phase().wire(),
        })
    }

    pub fn incoming(&self) -> Option<TransferProgress> {
        self.rx.as_ref().map(|r| TransferProgress {
            transfer: r.token,
            name: r.machine.meta.name.clone(),
            size: r.machine.meta.size,
            bytes_done: r.machine.bytes(),
            phase: r.machine.phase().wire(),
        })
    }

    /// The MIME type the sender announced for the incoming file.
    pub fn incoming_mime(&self) -> Option<&str> {
        self.rx.as_ref().map(|r| r.machine.meta.mime.as_str())
    }

    // ------------------------------------------------------------------
    // Small helpers
    // ------------------------------------------------------------------

    fn notify(&mut self, notice: Notice, detail: Option<&str>) {
        self.out.push(RoomEffect::Notify(RoomEvent {
            notice,
            detail: detail.map(str::to_owned),
        }));
    }

    fn arm(&mut self, id: TimerId, delay_ms: i64) {
        self.out.push(RoomEffect::ArmTimer { id, delay_ms });
    }

    fn cancel(&mut self, id: TimerId) {
        self.out.push(RoomEffect::CancelTimer(id));
    }

    fn random_secret(&mut self) -> Secret32 {
        let mut out = Zeroizing::new([0u8; 32]);
        self.env.random_bytes(out.as_mut());
        out
    }

    fn random_id(&mut self) -> TransferId {
        let mut id = [0u8; TRANSFER_ID_LEN];
        self.env.random_bytes(&mut id);
        TransferId::new(id)
    }

    fn signal(&mut self, msg: ClientMessage) -> bool {
        match self.socket {
            Some(socket) if self.socket_open => {
                self.out.push(RoomEffect::SendSignal { socket, msg });
                true
            }
            _ => false,
        }
    }

    fn is_current_pc(&self, pc: u64) -> bool {
        self.pc_active && pc == self.pc_counter
    }

    fn active_channel(&self) -> Option<ChannelRef> {
        if self.mode == Mode::Ws {
            self.socket.map(|id| ChannelRef {
                kind: ChannelKind::WsRelay,
                id,
            })
        } else if self.pc_active {
            Some(ChannelRef {
                kind: ChannelKind::DataChannel,
                id: self.pc_counter,
            })
        } else {
            None
        }
    }

    fn is_open(&self, channel: Option<ChannelRef>) -> bool {
        match channel {
            None => false,
            Some(ChannelRef {
                kind: ChannelKind::WsRelay,
                id,
            }) => self.socket_open && Some(id) == self.socket,
            Some(ChannelRef {
                kind: ChannelKind::DataChannel,
                id,
            }) => self.dc_open && self.pc_active && id == self.pc_counter,
        }
    }

    fn remember_transfer_id(&mut self, id: TransferId) {
        self.seen_transfer_ids.insert(id);
    }

    fn mark_transfer_ended(&mut self, id: TransferId) {
        self.ended_transfer_ids.insert(id);
    }

    // Every outgoing frame is encrypted here and handed over in order, under the
    // keys of the session it belongs to.
    #[allow(clippy::too_many_arguments)]
    fn send_frame(
        &mut self,
        channel: Option<ChannelRef>,
        frame_type: FrameType,
        id: TransferId,
        seq: u64,
        payload: &[u8],
        key: &AeadKey,
        notify_token: Option<u64>,
    ) -> bool {
        let (Some(channel), Some(role)) = (channel, self.my_role) else {
            return false;
        };
        if !self.is_open(Some(channel)) {
            return false;
        }
        let mut iv = [0u8; FRAME_IV_LEN];
        self.env.random_bytes(&mut iv);
        let Ok(frame) = frame::encode(frame_type, role, &id, seq, payload, key, &iv) else {
            return false;
        };
        // The relay counts every binary frame against the room's budget.
        if channel.kind == ChannelKind::WsRelay
            && let Some(budget) = self.relay_budget.as_mut()
        {
            budget.charge(frame.len() as u64);
        }
        self.out.push(RoomEffect::SendFrame {
            channel,
            bytes: Bytes(frame),
            notify_token,
        });
        true
    }

    fn send_ctrl(
        &mut self,
        channel: Option<ChannelRef>,
        id: TransferId,
        seq: u64,
        json: &str,
        key: &AeadKey,
    ) -> bool {
        self.send_frame(
            channel,
            FrameType::Ctrl,
            id,
            seq,
            json.as_bytes(),
            key,
            None,
        )
    }

    /// A control frame under the current session's key for `id`; false without a session.
    fn send_session_ctrl(
        &mut self,
        channel: Option<ChannelRef>,
        id: TransferId,
        seq: u64,
        json: &str,
    ) -> bool {
        let Some(key) = self.session.as_mut().map(|s| s.get(&id)) else {
            return false;
        };
        self.send_ctrl(channel, id, seq, json, &key)
    }

    // ------------------------------------------------------------------
    // Handshake
    // ------------------------------------------------------------------

    fn reset_handshake(&mut self) {
        self.cancel(TimerId::Hello);
        self.handshake = Handshake::Idle;
        self.my_nonce = None;
        self.peer_nonce = None;
        self.session = None;
        self.peer_caps.clear();
        self.my_sas_nonce = None;
        self.my_sas_revealed = false;
        self.peer_sas_commit = None;
        self.clear_session_sas();
        self.reset_chat();
        self.session_unconfirmed = false;
        self.cancel(TimerId::RelayRetry);
        self.relay_retry_armed = false;
        self.relay_busy_shown = false;
        self.relay_idle = false;
        self.relay_exhausted = false;
    }

    // A failed key check stays until the next pairing.
    fn handshake_failed(&self) -> bool {
        matches!(
            self.handshake,
            Handshake::Mismatch | Handshake::Outdated | Handshake::SasFailed
        )
    }

    fn fail_handshake(&mut self, kind: Handshake) {
        self.cancel(TimerId::Hello);
        if self.handshake == kind {
            return;
        }
        self.handshake = kind;
        self.abort_all_transfers_locally();
        let notice = match kind {
            Handshake::Mismatch => Notice::KeyMismatch,
            Handshake::SasFailed => Notice::SafetyCheckFailed,
            _ => Notice::PeerOutdated,
        };
        self.notify(notice, None);
    }

    fn send_hello(&mut self, channel: Option<ChannelRef>, nonce: &[u8; 32], sas_nonce: &[u8; 32]) {
        let id = self.random_id();
        // A peer reads only the capabilities it knows.
        self.offered_chat = self.policy.chat;
        let caps: &[&str] = if self.offered_chat {
            &[capabilities::CHAT, capabilities::SAS]
        } else {
            &[capabilities::SAS]
        };
        let hello = ctrl::hello(nonce, caps, Some(&sas::commit(sas_nonce)));
        let key = frame::hello_key(&self.room_key, &id);
        self.send_frame(
            channel,
            FrameType::Hello,
            id,
            0,
            hello.as_bytes(),
            &key,
            None,
        );
    }

    fn clear_session_sas(&mut self) {
        self.session_sas_nonce = None;
        self.session_peer_sas_commit = None;
        self.session_peer_offers_sas = false;
        self.safety_number = None;
    }

    fn session_nonces(&self) -> Option<SessionNonces> {
        let (mine, theirs, role) = (
            self.my_nonce.as_ref()?,
            self.peer_nonce.as_ref()?,
            self.my_role?,
        );
        Some(match role {
            Role::Initiator => SessionNonces::new(**mine, **theirs),
            Role::Responder => SessionNonces::new(**theirs, **mine),
        })
    }

    // Derives the session once both nonces are known and confirms it to the peer.
    fn update_session(&mut self) {
        let Some(nonces) = self.session_nonces() else {
            return;
        };
        self.session = Some(TransferKeyCache::new(
            self.room_key.clone(),
            nonces,
            TRANSFER_KEY_CACHE_MAX,
        ));
        self.clear_session_sas();
        self.session_peer_offers_sas = self.peer_sas_commit.is_some();
        // Reveal our SAS nonce only to a peer that committed to its own in this
        // session's hello, and only once.
        let mut reveal: Option<Secret32> = None;
        if let (Some(commit), Some(sas_nonce)) = (self.peer_sas_commit, self.my_sas_nonce.clone())
            && !self.my_sas_revealed
        {
            self.my_sas_revealed = true;
            reveal = Some(sas_nonce.clone());
            self.session_sas_nonce = Some(sas_nonce);
            self.session_peer_sas_commit = Some(commit);
        }
        let channel = self.active_channel();
        if self.is_open(channel) {
            let id = self.random_id();
            let ack = ctrl::hello_ack(reveal.as_ref().map(|r| &r[..]));
            self.send_session_ctrl(channel, id, 0, &ack);
        }
    }

    // A session change ends any transfer of the old session.
    fn end_transfers_for_new_session(&mut self) {
        if self.tx.is_some() || self.rx.is_some() {
            self.notify(Notice::SessionRenewed, None);
            self.abort_all_transfers_locally();
        }
    }

    fn enter_pending(&mut self) {
        self.handshake = Handshake::Pending;
        self.session_unconfirmed = false;
        self.arm(TimerId::Hello, HELLO_TIMEOUT_MS);
    }

    // Called whenever a transport opens (DataChannel or WS relay): new nonce, new session.
    fn start_handshake(&mut self, channel: Option<ChannelRef>) {
        let nonce = self.random_secret();
        let sas_nonce = self.random_secret();
        self.my_nonce = Some(nonce.clone());
        self.my_sas_nonce = Some(sas_nonce.clone());
        self.my_sas_revealed = false;
        self.session = None;
        self.clear_session_sas();
        self.reset_chat();
        self.send_hello(channel, &nonce, &sas_nonce);
        if self.handshake_failed() {
            return;
        }
        self.end_transfers_for_new_session();
        self.enter_pending();
        self.update_session();
    }

    fn accept_hello(
        &mut self,
        version_ok: bool,
        nonce: Option<&str>,
        caps: Vec<String>,
        sas_commit: Option<&str>,
    ) -> Result<(), ProtocolError> {
        if !version_ok {
            self.fail_handshake(Handshake::Outdated);
            return Ok(());
        }
        let nonce = nonce
            .and_then(bytes::base64url_decode)
            .and_then(|n| <[u8; SESSION_NONCE_LEN]>::try_from(n).ok())
            .map(Zeroizing::new)
            .ok_or_else(|| ProtocolError::integrity("Invalid hello nonce"))?;
        if self
            .peer_nonce
            .as_ref()
            .is_some_and(|p| bytes::constant_time_eq(&p[..], &nonce[..]))
        {
            return Ok(());
        }
        self.end_transfers_for_new_session();
        self.peer_nonce = Some(nonce);
        self.session = None;
        self.clear_session_sas();
        self.peer_sas_commit = sas_commit
            .filter(|_| caps.iter().any(|c| c == capabilities::SAS))
            .and_then(bytes::base64url_decode)
            .and_then(|c| <[u8; sas::COMMIT_LEN]>::try_from(c).ok());
        self.peer_caps = caps;
        self.reset_chat();
        if matches!(self.handshake, Handshake::Ok | Handshake::Pending) {
            self.enter_pending();
        }
        self.update_session();
        Ok(())
    }

    // The peer derived the same session key (its hello-ack decrypted under it).
    fn accept_hello_ack(&mut self, sas_nonce: Option<&str>) {
        if self.handshake != Handshake::Pending {
            return;
        }
        self.cancel(TimerId::Hello);
        self.handshake = Handshake::Ok;
        self.session_unconfirmed = false;
        self.notify(Notice::KeyVerified, None);
        self.show_safety_number(sas_nonce);
    }

    fn show_safety_number(&mut self, revealed: Option<&str>) {
        if !self.session_peer_offers_sas {
            self.safety_number = Some(SafetyNumber::PeerTooOld);
            self.notify(Notice::SafetyNumberPeerTooOld, None);
            return;
        }
        let theirs = revealed
            .and_then(bytes::base64url_decode)
            .map(Zeroizing::new);
        let (Some(mine), Some(peer_commit), Some(theirs)) = (
            self.session_sas_nonce.clone(),
            self.session_peer_sas_commit,
            theirs,
        ) else {
            // A session renewed without a new hello on one side: that side's SAS
            // nonce was already revealed, so this session has no number.
            self.safety_number = Some(SafetyNumber::Renewed);
            self.notify(Notice::SafetyNumberRenewed, None);
            return;
        };
        if !sas::opens(&peer_commit, &theirs) {
            self.fail_handshake(Handshake::SasFailed);
            return;
        }
        // `opens` checked the length.
        let Ok(theirs) = <[u8; sas::NONCE_LEN]>::try_from(&theirs[..]).map(Zeroizing::new) else {
            return;
        };
        let (Some(nonces), Some(role)) = (self.session_nonces(), self.my_role) else {
            return;
        };
        let (init_sas, resp_sas) = match role {
            Role::Initiator => (&mine, &theirs),
            Role::Responder => (&theirs, &mine),
        };
        let Some(number) = sas::number(&self.room_key, &self.room_id, &nonces, init_sas, resp_sas)
        else {
            return;
        };
        self.safety_number = Some(SafetyNumber::Shown(number.clone()));
        let changed = self
            .shown_sas
            .as_ref()
            .is_some_and(|previous| *previous != number);
        self.shown_sas = Some(number.clone());
        self.notify(
            if changed {
                Notice::SafetyNumberChanged
            } else {
                Notice::SafetyNumber
            },
            Some(&number),
        );
    }

    // ------------------------------------------------------------------
    // Chat
    // ------------------------------------------------------------------

    fn chat_enabled(&self) -> bool {
        self.offered_chat
            && self.peer_caps.iter().any(|c| c == capabilities::CHAT)
            && self.handshake == Handshake::Ok
            && self.session.is_some()
            && self.is_open(self.active_channel())
    }

    // A session change starts new chat streams; receipts of the old one cannot arrive any more.
    fn reset_chat(&mut self) {
        while let Some((_, local_id)) = self.chat_unacked.pop_front() {
            self.out.push(RoomEffect::ChatFailed {
                local_id,
                reason: ChatFailure::SessionEnded,
            });
        }
        self.my_chat_id = None;
        self.my_chat_next = 0;
        self.peer_chat_id = None;
        self.peer_chat_next = 0;
    }

    // The next frame of our chat stream: its seq, or None if it could not be sent.
    fn send_chat_frame(&mut self, json: &str) -> Option<u64> {
        let id = match self.my_chat_id {
            Some(id) => id,
            None => {
                let id = self.random_id();
                self.my_chat_id = Some(id);
                id
            }
        };
        let seq = self.my_chat_next;
        if seq > MAX_SEQ {
            return None;
        }
        let channel = self.active_channel();
        if !self.send_session_ctrl(channel, id, seq, json) {
            return None;
        }
        self.my_chat_next += 1;
        Some(seq)
    }

    fn send_chat(&mut self, local_id: u64, text: &str) {
        let failure = if !self.chat_enabled() {
            Some(ChatFailure::Unavailable)
        } else if text.is_empty() {
            Some(ChatFailure::Empty)
        } else if text.len() > chat::MAX_TEXT_BYTES {
            Some(ChatFailure::TooLong)
        } else if self.chat_unacked.len() >= chat::WINDOW {
            Some(ChatFailure::Busy)
        } else {
            None
        };
        if let Some(reason) = failure {
            self.out.push(RoomEffect::ChatFailed { local_id, reason });
            return;
        }
        let json = ctrl::chat(text);
        // The relay counts the message and its receipt against the room.
        let cost = 2 * FRAME_OVERHEAD as u64 + json.len() as u64 + 64;
        if self.mode == Mode::Ws
            && self
                .relay_budget
                .as_ref()
                .is_some_and(|b| b.remaining().saturating_sub(cost) < chat::RELAY_RESERVE)
        {
            self.out.push(RoomEffect::ChatFailed {
                local_id,
                reason: ChatFailure::NoRelayBudget,
            });
            return;
        }
        match self.send_chat_frame(&json) {
            Some(seq) => self.chat_unacked.push_back((seq, local_id)),
            None => self.out.push(RoomEffect::ChatFailed {
                local_id,
                reason: ChatFailure::Unavailable,
            }),
        }
    }

    // A frame of the peer's chat stream. A violation refuses the frame and
    // nothing else: chat never ends a file transfer.
    fn on_chat_frame(&mut self, id: TransferId, seq: u64, msg: &Ctrl) {
        let in_order = match self.peer_chat_id {
            None => seq == 0,
            Some(known) => id == known && seq == self.peer_chat_next,
        };
        if !self.chat_enabled() || !in_order {
            self.notify(Notice::ChatFrameRefused, None);
            return;
        }
        match msg {
            Ctrl::Chat { text: Some(text) }
                if !text.is_empty() && text.len() <= chat::MAX_TEXT_BYTES =>
            {
                self.peer_chat_id = Some(id);
                self.peer_chat_next = seq + 1;
                self.out.push(RoomEffect::ChatReceived {
                    text: Hidden(text.clone()),
                });
                self.send_chat_frame(&ctrl::chat_ack(seq));
            }
            Ctrl::ChatAck { seq: Some(up_to) }
                if *up_to >= 0 && (*up_to as u64) < self.my_chat_next =>
            {
                // A receipt for a frame we have not sent is not a receipt (refused above).
                let up_to = *up_to as u64;
                self.peer_chat_id = Some(id);
                self.peer_chat_next = seq + 1;
                while let Some(&(sent, local_id)) = self.chat_unacked.front() {
                    if sent > up_to {
                        break;
                    }
                    self.chat_unacked.pop_front();
                    self.out.push(RoomEffect::ChatDelivered { local_id });
                }
            }
            _ => self.notify(Notice::ChatFrameRefused, None),
        }
    }

    // ------------------------------------------------------------------
    // WebSocket relay
    // ------------------------------------------------------------------

    // The room's relay budget is spent: nothing more can cross the relay, so no
    // handshake is attempted (its frames would only be dropped by the server).
    fn show_relay_exhausted(&mut self) {
        if let Some(budget) = self.relay_budget.as_mut() {
            budget.exhaust();
        }
        self.abort_all_transfers_locally();
        if self.relay_exhausted || self.handshake_failed() {
            return;
        }
        self.reset_handshake();
        self.relay_exhausted = true;
        self.notify(Notice::RelayExhausted, None);
    }

    fn relay_below_minimum(&self) -> bool {
        self.relay_budget
            .as_ref()
            .is_some_and(RelayBudget::below_handshake_minimum)
    }

    // (Re)starts the key handshake over the relay: after the server freed an
    // idle relay, or when a full relay is retried. `notify_peer` asks the server
    // for the relay again, which also tells the peer.
    fn resume_relay(&mut self, notify_peer: bool) {
        if self.mode != Mode::Ws || !self.socket_open {
            return;
        }
        self.cancel(TimerId::RelayRetry);
        self.relay_retry_armed = false;
        self.relay_idle = false;
        if notify_peer {
            self.signal(ClientMessage::WsFallback);
        }
        if self.relay_below_minimum() {
            self.show_relay_exhausted();
            return;
        }
        self.start_handshake(self.active_channel());
    }

    fn activate_ws_fallback(&mut self, notify_peer: bool) {
        if self.mode == Mode::Ws {
            // The peer asked for the relay while we were waiting for it.
            if !notify_peer && (self.relay_idle || self.relay_retry_armed) {
                self.resume_relay(false);
            }
            return;
        }
        self.cleanup_peer();
        self.mode = Mode::Ws;
        self.tunnel_failed = false;
        if !self.socket_open {
            self.notify(Notice::RelayClosed, None);
            self.blocked = Some(Blocked::RelayClosed);
            return;
        }
        self.blocked = None;
        if notify_peer {
            self.signal(ClientMessage::WsFallback);
        }
        if self.relay_below_minimum() {
            self.show_relay_exhausted();
            return;
        }
        self.notify(
            if self.hide_ip_via_relay {
                Notice::RelayActiveHideIpNoPro
            } else {
                Notice::RelayActive
            },
            None,
        );
        // Files can be sent only once the key handshake completes.
        self.start_handshake(self.active_channel());
    }

    // Leaves and rejoins the room on a new signaling connection. The server then
    // pairs both peers afresh, so each side renegotiates from its current settings.
    fn rejoin_room(&mut self, close_tunnel: bool) -> bool {
        let Some(socket) = self.socket.filter(|_| self.socket_open) else {
            return false;
        };
        self.notify(Notice::Rejoining, None);
        if close_tunnel {
            // Otherwise a verified tunnel would be kept by the next `ready`.
            self.cleanup_peer();
            if !self.handshake_failed() {
                self.reset_handshake();
            }
        }
        self.rejoining = true;
        self.out.push(RoomEffect::CloseSignaling { socket });
        self.on_signaling_closed(CloseCause::Closed(1000));
        true
    }

    fn set_policy(&mut self, next: LocalPolicy) {
        let prev = self.policy;
        self.policy = next;
        if self.my_role.is_none() {
            // Without a peer the next `ready` reads the policy anyway.
            return;
        }
        if next.force_ws_relay && !prev.force_ws_relay {
            if self.pc_active {
                self.activate_ws_fallback(true);
            }
            return;
        }
        let would_use_web_rtc =
            next.web_rtc_available && !next.force_ws_relay && !(next.hide_ip && !self.turn_enabled);
        if self.mode == Mode::Ws && would_use_web_rtc && (prev.force_ws_relay || prev.hide_ip) {
            // On the relay with no reason left to be: there is no way back to
            // WebRTC on the same pairing, so re-pair.
            self.rejoin_room(false);
        } else if self.pc_active
            && (next.hide_ip != (self.ice_mode == IceMode::Relay) || !would_use_web_rtc)
        {
            // The tunnel was negotiated under the other candidate policy.
            self.rejoin_room(true);
        }
    }

    // ------------------------------------------------------------------
    // WebRTC
    // ------------------------------------------------------------------

    fn cleanup_peer(&mut self) {
        self.cancel(TimerId::Ice);
        if self.pc_active {
            self.out.push(RoomEffect::CloseWebRtc {
                pc: self.pc_counter,
            });
            self.pc_active = false;
        }
        self.dc_open = false;
        self.pc_disconnected = false;
        self.route_relay = None;
        self.abort_all_transfers_locally();
    }

    fn init_peer(&mut self, initiator: bool) {
        self.mode = Mode::WebRtc;
        self.hide_ip_via_relay = false;
        if self.policy.force_ws_relay || !self.policy.web_rtc_available {
            self.activate_ws_fallback(true);
            return;
        }
        if self.policy.hide_ip && !self.turn_enabled {
            // No TURN for this room: the relay also keeps our address from the peer.
            self.hide_ip_via_relay = true;
            self.activate_ws_fallback(true);
            return;
        }
        self.cleanup_peer();
        self.pc_counter += 1;
        self.pc_active = true;
        self.dc_ever_open = false;
        self.ice_mode = if self.policy.hide_ip {
            IceMode::Relay
        } else {
            IceMode::All
        };
        self.out.push(RoomEffect::StartWebRtc {
            pc: self.pc_counter,
            initiator,
            ice_servers: self.ice_servers.clone(),
            mode: self.ice_mode,
        });
        self.arm(TimerId::Ice, ICE_TIMEOUT_MS);
    }

    fn on_local_sdp(&mut self, kind: SdpKind, sdp: &str) {
        // Candidates travel only as `candidate` messages, where the policy sees each one.
        let clean = sdp
            .split("\r\n")
            .filter(|l| !l.starts_with("a=candidate:"))
            .collect::<Vec<_>>()
            .join("\r\n");
        self.signal(match kind {
            SdpKind::Offer => ClientMessage::Offer { sdp: clean },
            SdpKind::Answer => ClientMessage::Answer { sdp: clean },
        });
    }

    fn on_local_candidate(
        &mut self,
        candidate: &str,
        sdp_mid: Option<String>,
        sdp_mline_index: Option<u16>,
    ) {
        if !self.socket_open {
            return;
        }
        let Some(line) = candidates::to_signal(candidate, self.ice_mode) else {
            return;
        };
        if self.candidates_sent >= MAX_CANDIDATES_PER_PAIRING {
            return;
        }
        self.candidates_sent += 1;
        if candidates::exposes_ip(Some(&line), None, None, None) {
            self.local_ip_signaled = true;
        }
        remember_reflexive(&mut self.local_reflexive, &line);
        self.signal(ClientMessage::Candidate {
            candidate: line,
            sdp_mid,
            sdp_mline_index,
        });
    }

    fn on_pc_state(&mut self, state: PcState) {
        match state {
            PcState::Connected => self.pc_disconnected = false,
            PcState::Disconnected => {
                self.pc_disconnected = true;
                self.notify(Notice::TunnelDisconnected, None);
            }
            PcState::Failed if !self.dc_ever_open => {
                self.notify(Notice::WebRtcFailed, None);
                self.activate_ws_fallback(true);
            }
            PcState::Failed => {
                // The tunnel was up and is gone. Gathering candidates again
                // (possibly on another network) is the user's decision: wait for
                // Reconnect, or for the peer to ask for the relay.
                self.cleanup_peer();
                if !self.handshake_failed() {
                    self.reset_handshake();
                }
                self.tunnel_failed = true;
                self.notify(Notice::TunnelFailed, None);
            }
        }
    }

    fn on_data_channel_opened(&mut self) {
        self.cancel(TimerId::Ice);
        self.dc_open = true;
        self.dc_ever_open = true;
        self.pc_disconnected = false;
        self.notify(Notice::TunnelOpen, None);
        self.start_handshake(self.active_channel());
    }

    fn on_data_channel_closed(&mut self) {
        self.dc_open = false;
        self.notify(Notice::TunnelClosed, None);
        if self.peer_away {
            // The peer had already left the room: it is gone, wait for a new pairing.
            self.enter_standby();
            return;
        }
        self.abort_all_transfers_locally();
        self.blocked = Some(Blocked::TunnelClosed);
    }

    // ------------------------------------------------------------------
    // Signaling
    // ------------------------------------------------------------------

    // Back to "waiting for a peer": no transport, no session, no roles.
    fn enter_standby(&mut self) {
        self.peer_away = false;
        self.mode = Mode::WebRtc;
        self.turn_enabled = false;
        self.hide_ip_via_relay = false;
        self.tunnel_failed = false;
        self.blocked = None;
        self.cleanup_peer();
        self.reset_handshake();
        self.my_role = None;
        self.peer_role = None;
    }

    // A verified DataChannel does not need signaling any more.
    fn is_direct_tunnel_up(&self) -> bool {
        self.mode == Mode::WebRtc
            && self.pc_active
            && self.dc_open
            && self.handshake == Handshake::Ok
    }

    fn connect_signaling(&mut self) {
        self.socket_counter += 1;
        self.socket = Some(self.socket_counter);
        self.socket_open = false;
        self.out.push(RoomEffect::OpenSignaling {
            socket: self.socket_counter,
        });
    }

    fn on_signaling_opened(&mut self) {
        self.socket_open = true;
        // The backoff resets only once this connection has proved stable.
        self.arm(TimerId::Stable, RECONNECT_STABLE_MS);
        self.notify(
            if self.signaling_lost {
                Notice::Rejoining
            } else {
                Notice::SignalingConnected
            },
            None,
        );
        let join = ClientMessage::Join {
            room: self.room_id.clone(),
            token: self.token.as_str().to_owned(),
        };
        self.signal(join);
    }

    fn on_signaling_closed(&mut self, cause: CloseCause) {
        self.cancel(TimerId::Stable);
        self.socket = None;
        self.socket_open = false;
        if !self.signaling_lost {
            self.signaling_lost = true;
            self.full_retry_until = self.env.now_ms().saturating_add(FULL_RETRY_MS);
            // rejoin_room() closed it on purpose and has already said why.
            if !self.rejoining {
                let notice = if self.is_direct_tunnel_up() {
                    Notice::SignalingLostTunnelUp
                } else {
                    Notice::SignalingLost
                };
                self.notify(notice, None);
            }
        }
        self.rejoining = false;
        if self.mode == Mode::Ws {
            // The relay was the transport: its transfers and session are gone.
            self.abort_all_transfers_locally();
            self.reset_handshake();
            self.blocked = Some(Blocked::RelayClosed);
        }
        if cause == CloseCause::HttpRejected(403) {
            // A wrong Origin stays wrong: retrying would only spend the server's rate limit.
            self.fatal = Some(FatalReason::OriginRejected);
            self.notify(Notice::OriginRejected, None);
            return;
        }
        let jitter = self.env.jitter();
        let delay = reconnect_delay(i64::from(self.ws_attempt), jitter);
        self.ws_attempt = self.ws_attempt.saturating_add(1);
        self.arm(TimerId::Reconnect, delay);
    }

    fn handle_signal(&mut self, msg: ServerMessage) {
        match msg {
            ServerMessage::WsFallback => self.activate_ws_fallback(false),
            ServerMessage::Full => {
                // After a drop, the server may still hold our old socket until its
                // heartbeat notices: retry for a while before giving up.
                if let Some(socket) = self.socket
                    && self.signaling_lost
                    && self.env.now_ms() < self.full_retry_until
                {
                    self.out.push(RoomEffect::CloseSignaling { socket });
                    self.on_signaling_closed(CloseCause::Closed(1000));
                    return;
                }
                self.blocked = Some(Blocked::RoomFull);
                self.notify(Notice::RoomFull, None);
            }
            ServerMessage::Error { reason } => self.on_server_error(reason.as_deref()),
            ServerMessage::PeerLeft => {
                if self.is_direct_tunnel_up() {
                    // Only the peer's signaling connection dropped: the tunnel and
                    // any transfer carry on. If the DataChannel closes later,
                    // standby follows.
                    self.peer_away = true;
                    self.notify(Notice::PeerSignalingAway, None);
                    return;
                }
                self.notify(Notice::PeerLeft, None);
                self.enter_standby();
            }
            ServerMessage::Ready {
                initiator,
                ice_servers,
                turn_enabled,
                ws_relay_cap,
                ws_relay_remaining,
            } => {
                self.peer_away = false;
                if self.signaling_lost {
                    self.signaling_lost = false;
                    self.notify(Notice::SignalingRestored, None);
                }
                self.relay_budget = Some(RelayBudget::from_ready(
                    ws_relay_cap,
                    ws_relay_remaining,
                    turn_enabled,
                ));
                if self.is_direct_tunnel_up() {
                    // Re-pairing after a signaling drop: the verified tunnel to the
                    // same peer is still up, so keep it (and its roles and session).
                    self.turn_enabled = turn_enabled;
                    self.notify(Notice::KeptTunnel, None);
                    return;
                }
                self.reset_handshake();
                // A new pairing: the next number is not a change.
                self.shown_sas = None;
                let role = if initiator {
                    Role::Initiator
                } else {
                    Role::Responder
                };
                self.my_role = Some(role);
                self.peer_role = Some(role.peer());
                self.turn_enabled = turn_enabled;
                if !ice_servers.is_empty() {
                    self.ice_servers = ice_servers;
                }
                self.blocked = None;
                self.tunnel_failed = false;
                // The server counts candidates per pairing.
                self.candidates_sent = 0;
                self.local_reflexive.clear();
                self.remote_reflexive.clear();
                self.notify(
                    Notice::PeerDetected,
                    Some(if turn_enabled { "turn" } else { "stun" }),
                );
                self.init_peer(initiator);
            }
            ServerMessage::Offer { sdp } => {
                if self.pc_active {
                    self.out.push(RoomEffect::ApplyRemoteSdp {
                        pc: self.pc_counter,
                        kind: SdpKind::Offer,
                        sdp: Hidden(sdp),
                    });
                }
            }
            ServerMessage::Answer { sdp } => {
                if self.pc_active {
                    self.out.push(RoomEffect::ApplyRemoteSdp {
                        pc: self.pc_counter,
                        kind: SdpKind::Answer,
                        sdp: Hidden(sdp),
                    });
                }
            }
            ServerMessage::Candidate {
                candidate,
                sdp_mid,
                sdp_mline_index,
            } => {
                // Browsers mark the end of candidates with an empty one.
                if self.pc_active && !candidate.trim().is_empty() {
                    remember_reflexive(&mut self.remote_reflexive, &candidate);
                    self.out.push(RoomEffect::AddRemoteCandidate {
                        pc: self.pc_counter,
                        candidate: Hidden(candidate),
                        sdp_mid,
                        sdp_mline_index,
                    });
                }
            }
        }
    }

    fn on_server_error(&mut self, reason: Option<&str>) {
        match reason {
            Some(signaling::RELAY_LIMIT_EXCEEDED) => {
                if self.mode == Mode::Ws {
                    self.show_relay_exhausted();
                } else if let Some(budget) = self.relay_budget.as_mut() {
                    budget.exhaust();
                }
            }
            Some(signaling::RELAY_BUSY) => {
                // The server's relay is full and it did not carry our hello: that
                // is not an outdated peer. Say so and retry, instead of "verifying".
                self.cancel(TimerId::Hello);
                if self.mode == Mode::Ws && !self.handshake_failed() {
                    self.handshake = Handshake::Idle;
                    if !self.relay_busy_shown {
                        self.relay_busy_shown = true;
                        self.notify(Notice::RelayBusy, None);
                    }
                    self.relay_retry_armed = true;
                    self.arm(TimerId::RelayRetry, RELAY_BUSY_RETRY_MS);
                }
            }
            Some(signaling::RELAY_IDLE) => {
                // The server freed this room's relay slot after a while without transfers.
                if self.mode == Mode::Ws && !self.handshake_failed() && !self.relay_exhausted {
                    self.abort_all_transfers_locally();
                    self.reset_handshake();
                    self.relay_idle = true;
                    self.notify(Notice::RelayIdle, None);
                }
            }
            Some(signaling::INVALID_ROOM) => {
                self.fatal = Some(FatalReason::InvalidRoom);
                self.notify(Notice::ServerError, reason);
            }
            _ => {
                let detail: Option<String> = reason.map(|r| r.chars().take(64).collect());
                self.notify(Notice::ServerError, detail.as_deref());
            }
        }
    }

    fn on_timer(&mut self, id: TimerId) {
        match id {
            TimerId::Reconnect => {
                if self.socket.is_none() && self.fatal.is_none() {
                    self.connect_signaling();
                }
            }
            TimerId::Stable => {
                if self.socket_open {
                    self.ws_attempt = 0;
                }
            }
            TimerId::Hello => {
                if self.handshake != Handshake::Pending || !self.is_open(self.active_channel()) {
                    return;
                }
                if self.peer_nonce.is_none() {
                    self.fail_handshake(Handshake::Outdated);
                } else {
                    self.session_unconfirmed = true;
                    self.notify(Notice::SessionUnconfirmed, None);
                }
            }
            TimerId::Ice => {
                if self.pc_active && !self.dc_open {
                    self.notify(Notice::WebRtcTimeout, None);
                    self.activate_ws_fallback(true);
                }
            }
            TimerId::RelayRetry => {
                if self.relay_retry_armed {
                    self.relay_retry_armed = false;
                    self.resume_relay(true);
                }
            }
            TimerId::TxWatchdog => self.on_tx_watchdog(),
        }
    }

    // ------------------------------------------------------------------
    // Transfers: shared
    // ------------------------------------------------------------------

    // The transport is gone: end both directions without notifying the peer.
    fn abort_all_transfers_locally(&mut self) {
        if let Some(t) = self.tx.as_mut() {
            if t.window.end_unconfirmed() {
                let name = t.name.clone();
                self.notify(Notice::SentUnconfirmed, Some(&name));
                self.finish_tx();
            } else {
                self.abort_tx(None, Notice::SendInterrupted, None);
            }
        }
        if let Some(name) = self.rx.as_ref().map(|r| r.machine.meta.name.clone()) {
            self.notify(Notice::ReceiveInterrupted, Some(&name));
        }
        self.reset_rx_state();
    }

    // ------------------------------------------------------------------
    // Transfers: receiving
    // ------------------------------------------------------------------

    fn reset_rx_state(&mut self) {
        let Some(prev) = self.rx.take() else {
            return;
        };
        self.rx_busy = false;
        self.mark_transfer_ended(prev.id);
        if !prev.committed {
            self.out.push(RoomEffect::DiscardSink {
                transfer: prev.token,
            });
        }
    }

    // Sends a reply (receiver to sender) for the incoming transfer.
    fn rx_reply(&mut self, json: &str) {
        let Some(rx) = self.rx.as_mut() else {
            return;
        };
        let seq = rx.machine.next_reply_seq();
        let (id, key) = (rx.id, rx.key.clone());
        self.send_ctrl(self.active_channel(), id, seq, json, &key);
    }

    // Local abort of the incoming transfer; tells the sender why.
    fn abort_rx(&mut self, reason: AbortReason, notice: Notice, detail: Option<&str>) {
        let Some(rx) = self.rx.as_mut() else {
            return;
        };
        let name = rx.machine.meta.name.clone();
        if rx.machine.abort() {
            self.rx_reply(&ctrl::abort(reason));
        }
        self.notify(notice, Some(detail.unwrap_or(&name)));
        self.reset_rx_state();
    }

    fn on_incoming_meta(&mut self, id: TransferId, raw: &JsonObject) -> Result<(), ProtocolError> {
        let channel = self.active_channel();
        let meta = match ctrl::parse_meta(raw) {
            Ok(meta) => meta,
            Err(e) => {
                self.mark_transfer_ended(id);
                self.send_session_ctrl(channel, id, 1, &ctrl::abort(AbortReason::Integrity));
                return Err(e);
            }
        };
        // One incoming transfer at a time; an outgoing one does not count.
        if self.rx.is_some() {
            self.mark_transfer_ended(id);
            self.send_session_ctrl(channel, id, 1, &ctrl::decline(DeclineReason::Busy));
            self.notify(Notice::DeclinedBusy, Some(&meta.name));
            return Ok(());
        }
        let key = self
            .session
            .as_mut()
            .map(|s| s.get(&id))
            .ok_or_else(|| ProtocolError::integrity("No session"))?;
        self.transfer_counter += 1;
        let name = meta.name.clone();
        self.rx = Some(Rx {
            token: self.transfer_counter,
            id,
            key,
            machine: RxStateMachine::new(meta),
            pending_ack: None,
            committed: false,
        });
        self.notify(Notice::IncomingOffer, Some(&name));
        Ok(())
    }

    fn accept_rx(&mut self) {
        let Some(rx) = self.rx.as_mut() else {
            return;
        };
        if rx.machine.phase() != RxPhase::Offered || rx.machine.accept().is_err() {
            return;
        }
        let name = rx.machine.meta.name.clone();
        self.rx_reply(&ctrl::accept());
        self.notify(Notice::Receiving, Some(&name));
    }

    fn decline_rx(&mut self, reason: DeclineReason) {
        let Some(rx) = self.rx.as_mut() else {
            return;
        };
        if rx.machine.phase() != RxPhase::Offered || rx.machine.decline().is_err() {
            return;
        }
        self.rx_reply(&ctrl::decline(reason));
        self.reset_rx_state();
    }

    fn on_incoming_data(&mut self, seq: u64, data: Vec<u8>) -> Result<(), ProtocolError> {
        let Some(rx) = self.rx.as_mut() else {
            return Err(ProtocolError::integrity("Chunk from an unknown transfer"));
        };
        rx.pending_ack = rx.machine.on_data(seq, data.len())?;
        // The next frame is looked at only after this chunk is written, so
        // replies keep their order and at most the credit window is held in memory.
        let token = rx.token;
        self.rx_busy = true;
        self.out.push(RoomEffect::WriteChunk {
            transfer: token,
            bytes: Bytes(data),
        });
        Ok(())
    }

    fn on_chunk_written(&mut self, token: u64) {
        let Some(rx) = self.rx.as_mut().filter(|r| r.token == token) else {
            return;
        };
        self.rx_busy = false;
        if let Some(ack) = rx.pending_ack.take() {
            self.rx_reply(&ctrl::ack(ack, false));
        }
    }

    fn on_incoming_done(&mut self, seq: u64, done: &Ctrl) -> Result<(), ProtocolError> {
        let Some(rx) = self.rx.as_mut() else {
            return Err(ProtocolError::integrity(
                "Control frame from an unknown transfer",
            ));
        };
        let ack = rx.machine.on_done(seq, done)?;
        let token = rx.token;
        self.rx_reply(&ctrl::ack(ack, true));
        // Committed to its destination only now, after verification.
        self.rx_busy = true;
        self.out.push(RoomEffect::CommitSink { transfer: token });
        Ok(())
    }

    fn on_sink_committed(&mut self, token: u64) {
        let Some(rx) = self.rx.as_mut().filter(|r| r.token == token) else {
            return;
        };
        self.rx_busy = false;
        if rx.machine.complete().is_err() {
            return;
        }
        rx.committed = true;
        let name = rx.machine.meta.name.clone();
        self.rx_reply(&ctrl::complete());
        self.notify(Notice::Saved, Some(&name));
        self.reset_rx_state();
    }

    fn on_incoming_abort(&mut self, seq: u64, reason: Option<&str>) -> Result<(), ProtocolError> {
        let Some(rx) = self.rx.as_mut() else {
            return Err(ProtocolError::integrity(
                "Control frame from an unknown transfer",
            ));
        };
        rx.machine.on_abort(seq)?;
        let reason = AbortReason::from_wire(reason).map_or("unknown", AbortReason::wire);
        self.notify(Notice::SenderAborted, Some(reason));
        self.reset_rx_state();
        Ok(())
    }

    // Refuses frames before decryption: DATA and replies only for an active
    // transfer, and a new transfer (seq 0) only with an unseen transfer ID.
    fn lookup_rx_key(
        &mut self,
        id: &TransferId,
        frame_type: FrameType,
        seq: u64,
    ) -> Result<Arc<AeadKey>, FrameError> {
        if frame_type == FrameType::Hello {
            if seq != 0 {
                return Err(FrameError::Rejected("Malformed hello"));
            }
            if self.seen_transfer_ids.contains(id) {
                return Err(FrameError::Rejected("Replayed hello"));
            }
            return Ok(Arc::new(frame::hello_key(&self.room_key, id)));
        }
        let rx_active = self.rx.as_ref().is_some_and(|r| r.id == *id);
        let tx_active = self.tx.as_ref().is_some_and(|t| t.id == *id);
        let peer_chat = self.peer_chat_id == Some(*id);
        let handshake_ok = self.handshake == Handshake::Ok;
        let seen = self.seen_transfer_ids.contains(id);
        let ended = self.ended_transfer_ids.contains(id);
        // Session frames before both nonces are known (e.g. a hello-ack of a superseded session).
        let Some(keys) = self.session.as_mut() else {
            return Err(FrameError::Stale);
        };
        if !rx_active && !tx_active && ended {
            return Err(FrameError::Dropped);
        }
        if frame_type == FrameType::Data || seq != 0 {
            // Later frames of the peer's chat stream; on_chat_frame checks their order.
            if frame_type == FrameType::Ctrl && peer_chat && handshake_ok {
                return Ok(keys.get(id));
            }
            let allowed = rx_active || (tx_active && frame_type == FrameType::Ctrl);
            if !allowed || !handshake_ok {
                return Err(FrameError::Rejected("Frame from an unknown transfer"));
            }
        } else if seen {
            return Err(FrameError::Rejected("Replayed transfer"));
        }
        Ok(keys.get(id))
    }

    fn handle_incoming_frame(&mut self, bytes: &[u8]) -> Result<(), Refusal> {
        let Some(sender_role) = self.peer_role else {
            return Ok(());
        };
        if self.handshake_failed() {
            return Ok(());
        }
        let frame = match frame::decode(bytes, sender_role, |id, t, seq| {
            self.lookup_rx_key(id, t, seq)
        }) {
            Ok(frame) => frame,
            Err(FrameError::Legacy) => {
                self.fail_handshake(Handshake::Outdated);
                return Ok(());
            }
            Err(FrameError::Stale) => return Ok(()),
            Err(FrameError::Auth) if self.handshake != Handshake::Ok => {
                // A hello that fails is a wrong room key. A session frame that
                // fails before the session is confirmed is a hello-ack from a
                // superseded session: ignore it.
                if bytes.first() == Some(&FRAME_TYPE_HELLO) {
                    self.fail_handshake(Handshake::Mismatch);
                }
                return Ok(());
            }
            Err(e) => return Err(e.into()),
        };

        if frame.frame_type == FrameType::Hello {
            self.remember_transfer_id(frame.transfer_id);
            let Ctrl::Hello {
                version_ok,
                nonce,
                caps,
                sas_commit,
            } = Ctrl::decode(&frame.payload)?
            else {
                return Err(ProtocolError::integrity("Unexpected hello frame").into());
            };
            self.accept_hello(version_ok, nonce.as_deref(), caps, sas_commit.as_deref())?;
            return Ok(());
        }

        // Replies to our own outgoing transfer.
        if self.tx.as_ref().is_some_and(|t| t.id == frame.transfer_id) {
            match Ctrl::decode(&frame.payload) {
                Ok(reply) => self.on_tx_reply(frame.seq, &reply),
                Err(_) => self.abort_tx(
                    Some(AbortReason::Integrity),
                    Notice::SendAborted,
                    Some("malformed reply"),
                ),
            }
            return Ok(());
        }

        if frame.frame_type == FrameType::Ctrl {
            // A later frame of the peer's chat stream. One that does not decode is
            // refused like any other chat violation: it never ends a file transfer.
            if frame.seq != 0 && self.peer_chat_id == Some(frame.transfer_id) {
                match Ctrl::decode(&frame.payload) {
                    Ok(msg) => self.on_chat_frame(frame.transfer_id, frame.seq, &msg),
                    Err(_) => self.notify(Notice::ChatFrameRefused, None),
                }
                return Ok(());
            }
            let msg = Ctrl::decode(&frame.payload)?;
            if frame.seq == 0 {
                self.remember_transfer_id(frame.transfer_id);
                if let Ctrl::HelloAck { sas_nonce } = &msg {
                    self.accept_hello_ack(sas_nonce.as_deref());
                    return Ok(());
                }
                if self.handshake != Handshake::Ok {
                    return Err(ProtocolError::integrity(
                        "Control frame before the session is confirmed",
                    )
                    .into());
                }
                return match &msg {
                    Ctrl::Chat { .. } | Ctrl::ChatAck { .. } => {
                        self.on_chat_frame(frame.transfer_id, frame.seq, &msg);
                        Ok(())
                    }
                    Ctrl::Meta(raw) => Ok(self.on_incoming_meta(frame.transfer_id, raw)?),
                    _ => Err(ProtocolError::integrity("Unexpected control frame").into()),
                };
            }
            if !self.rx.as_ref().is_some_and(|r| r.id == frame.transfer_id) {
                return Err(
                    ProtocolError::integrity("Control frame from an unknown transfer").into(),
                );
            }
            return match &msg {
                Ctrl::Done { .. } => Ok(self.on_incoming_done(frame.seq, &msg)?),
                Ctrl::Abort { reason } => Ok(self.on_incoming_abort(frame.seq, reason.as_deref())?),
                _ => Err(ProtocolError::integrity("Unexpected control frame").into()),
            };
        }

        // DATA
        if !self.rx.as_ref().is_some_and(|r| r.id == frame.transfer_id) {
            return Err(ProtocolError::integrity("Chunk from an unknown transfer").into());
        }
        Ok(self.on_incoming_data(frame.seq, frame.payload)?)
    }

    fn enqueue_incoming_binary(&mut self, channel: ChannelRef, bytes: Vec<u8>) {
        // The server counted this frame against the room, whatever becomes of it here.
        if channel.kind == ChannelKind::WsRelay {
            if Some(channel.id) != self.socket {
                return;
            }
            if self.mode == Mode::Ws
                && let Some(budget) = self.relay_budget.as_mut()
            {
                budget.charge(bytes.len() as u64);
            }
        } else if !self.is_current_pc(channel.id) {
            return;
        }
        let is_data = bytes.first() == Some(&FRAME_TYPE_DATA);
        let full = if is_data {
            self.rx_pending_data >= RX_MAX_PENDING_CHUNKS
        } else {
            self.rx_pending_ctrl >= RX_MAX_PENDING_CTRL
        };
        if full {
            // The sender ignored the credit window: drop the frame and abort once.
            if !self.rx_overflow_queued {
                self.rx_overflow_queued = true;
                self.inbound.push_back(Inbound::Overflow);
            }
            return;
        }
        if is_data {
            self.rx_pending_data += 1;
        } else {
            self.rx_pending_ctrl += 1;
        }
        self.inbound.push_back(Inbound::Frame(bytes));
    }

    fn drain_inbound(&mut self) {
        while !self.rx_busy {
            let Some(item) = self.inbound.pop_front() else {
                break;
            };
            let bytes = match item {
                Inbound::Overflow => {
                    self.rx_overflow_queued = false;
                    self.abort_rx(
                        AbortReason::Integrity,
                        Notice::ReceiveAborted,
                        Some("the peer exceeded the credit window"),
                    );
                    continue;
                }
                Inbound::Frame(bytes) => bytes,
            };
            if bytes.first() == Some(&FRAME_TYPE_DATA) {
                self.rx_pending_data -= 1;
            } else {
                self.rx_pending_ctrl -= 1;
            }
            match self.handle_incoming_frame(&bytes) {
                Ok(()) | Err(Refusal::Frame(FrameError::Dropped)) => {}
                Err(Refusal::Frame(e)) => {
                    // A refused frame from another transfer does not end the active one.
                    if self.rx.is_some() && !matches!(e, FrameError::Rejected(_)) {
                        self.abort_rx(
                            AbortReason::Integrity,
                            Notice::ReceiveAborted,
                            Some(e.code()),
                        );
                    } else {
                        self.notify(Notice::FrameRefused, Some(e.code()));
                    }
                }
                Err(Refusal::Protocol(e)) => {
                    if self.rx.is_some() {
                        self.abort_rx(e.reason, Notice::ReceiveAborted, Some(e.reason.wire()));
                    } else {
                        self.notify(Notice::FrameRefused, Some(e.reason.wire()));
                    }
                }
            }
        }
    }

    // ------------------------------------------------------------------
    // Transfers: sending
    // ------------------------------------------------------------------

    fn send_file(&mut self, name: String, size: u64, mime: &str) {
        let channel = self.active_channel();
        let Some(channel) = channel.filter(|c| self.is_open(Some(*c))) else {
            return;
        };
        if self.tx.is_some() || self.handshake != Handshake::Ok || self.session.is_none() {
            return;
        }
        let chunk_count = size.div_ceil(CHUNK_SIZE);
        if chunk_count > MAX_FILE_CHUNKS {
            self.notify(Notice::FileTooLarge, Some(&name));
            return;
        }
        // The relay cap is per room and counts both directions, so check what is left.
        if self.mode == Mode::Ws
            && self
                .relay_budget
                .as_ref()
                .is_some_and(|b| !b.fits(size, CHUNK_SIZE))
        {
            self.notify(Notice::DoesNotFitRelay, Some(&name));
            return;
        }
        let now = self.env.now_ms();
        let Ok(window) = TxWindow::new(chunk_count, now, TxConfig::default()) else {
            self.notify(Notice::FileTooLarge, Some(&name));
            return;
        };
        let id = self.random_id();
        let Some(key) = self.session.as_mut().map(|s| s.get(&id)) else {
            return;
        };
        self.transfer_counter += 1;
        let meta = ctrl::meta(&name, size, mime, chunk_count);
        self.tx = Some(Tx {
            token: self.transfer_counter,
            id,
            name: name.clone(),
            size,
            channel,
            key: key.clone(),
            window,
            read_outstanding: false,
            awaiting_flush: false,
        });
        self.arm(TimerId::TxWatchdog, TX_WATCHDOG_MS);
        if !self.send_ctrl(Some(channel), id, 0, &meta, &key) {
            self.abort_tx(None, Notice::SendInterrupted, None);
            return;
        }
        self.notify(Notice::Offered, Some(&name));
    }

    // Moves the outgoing transfer on after anything that may have unblocked it.
    fn advance_tx(&mut self) {
        let Some(t) = self.tx.as_mut() else {
            return;
        };
        let name = t.name.clone();
        match t.window.phase() {
            TxPhase::Offered | TxPhase::AwaitingComplete => {}
            TxPhase::Sending => {
                if t.read_outstanding || t.awaiting_flush {
                    return;
                }
                let channel = t.channel;
                if !self.is_open(Some(channel)) {
                    self.abort_tx(None, Notice::SendInterrupted, None);
                    return;
                }
                let now = self.env.now_ms();
                let Some(t) = self.tx.as_mut() else {
                    return;
                };
                let chunks = t.window.chunks();
                if t.window.data_sent() == chunks {
                    let Ok(seq) = t.window.done_seq(now) else {
                        return;
                    };
                    let (id, key, size) = (t.id, t.key.clone(), t.size);
                    self.send_ctrl(Some(channel), id, seq, &ctrl::done(chunks, size), &key);
                    self.notify(Notice::AwaitingConfirmation, Some(&name));
                } else if t.window.can_send_data() {
                    let offset = t.window.data_sent() * CHUNK_SIZE;
                    t.read_outstanding = true;
                    let length = CHUNK_SIZE.min(t.size - offset) as usize;
                    let transfer = t.token;
                    self.out.push(RoomEffect::ReadChunk {
                        transfer,
                        offset,
                        length,
                    });
                }
            }
            TxPhase::Declined => {
                let notice = match t.window.decline_reason() {
                    Some(DeclineReason::Size) => Notice::NotSentTooLargeForPeer,
                    Some(DeclineReason::Busy) => Notice::NotSentPeerBusy,
                    _ => Notice::NotSentDeclined,
                };
                self.notify(notice, Some(&name));
                self.finish_tx();
            }
            TxPhase::Delivered => {
                self.notify(Notice::Delivered, Some(&name));
                self.finish_tx();
            }
            TxPhase::Aborted | TxPhase::Unconfirmed => self.finish_tx(),
        }
    }

    fn on_chunk_read(&mut self, token: u64, bytes: &[u8]) {
        let Some(t) = self.tx.as_mut().filter(|t| t.token == token) else {
            return;
        };
        t.read_outstanding = false;
        if t.window.phase() != TxPhase::Sending {
            self.advance_tx();
            return;
        }
        let offset = t.window.data_sent() * CHUNK_SIZE;
        let expected = CHUNK_SIZE.min(t.size - offset) as usize;
        if bytes.len() != expected {
            self.abort_tx(
                Some(AbortReason::Disk),
                Notice::SendAborted,
                Some("the file changed while it was being sent"),
            );
            return;
        }
        let now = self.env.now_ms();
        let Some(t) = self.tx.as_mut() else {
            return;
        };
        let Ok(seq) = t.window.next_data_seq(now) else {
            self.abort_tx(None, Notice::SendInterrupted, None);
            return;
        };
        t.awaiting_flush = true;
        let (channel, id, key) = (t.channel, t.id, t.key.clone());
        if !self.send_frame(
            Some(channel),
            FrameType::Data,
            id,
            seq,
            bytes,
            &key,
            Some(token),
        ) {
            self.abort_tx(None, Notice::SendInterrupted, None);
        }
    }

    fn finish_tx(&mut self) {
        let Some(t) = self.tx.take() else {
            return;
        };
        self.cancel(TimerId::TxWatchdog);
        self.mark_transfer_ended(t.id);
    }

    // Local abort of the outgoing transfer. `reason` None: the transport is gone, the peer is not told.
    fn abort_tx(&mut self, reason: Option<AbortReason>, notice: Notice, detail: Option<&str>) {
        let Some(t) = self.tx.as_mut() else {
            return;
        };
        let Some(seq) = t.window.abort_seq(reason.unwrap_or(AbortReason::User)) else {
            return;
        };
        let (channel, id, key, name) = (t.channel, t.id, t.key.clone(), t.name.clone());
        if let Some(reason) = reason {
            self.send_ctrl(Some(channel), id, seq, &ctrl::abort(reason), &key);
        }
        self.notify(notice, Some(detail.unwrap_or(&name)));
        self.finish_tx();
    }

    fn on_tx_reply(&mut self, seq: u64, reply: &Ctrl) {
        let now = self.env.now_ms();
        let Some(t) = self.tx.as_mut() else {
            return;
        };
        let kind = match t.window.on_reply(seq, Some(reply), now) {
            Ok(kind) => kind,
            Err(e) => {
                self.abort_tx(
                    Some(e.reason),
                    Notice::SendAborted,
                    Some("protocol violation"),
                );
                return;
            }
        };
        let (name, abort_reason) = (t.name.clone(), t.window.abort_reason());
        match kind {
            Reply::Abort => {
                self.notify(Notice::ReceiverAborted, abort_reason.map(AbortReason::wire))
            }
            Reply::Accept => self.notify(Notice::Sending, Some(&name)),
            _ => {}
        }
        self.advance_tx();
    }

    fn on_tx_watchdog(&mut self) {
        let now = self.env.now_ms();
        let Some(t) = self.tx.as_mut() else {
            return;
        };
        match t.window.timed_out(now) {
            None => self.arm(TimerId::TxWatchdog, TX_WATCHDOG_MS),
            Some(Timeout::Unconfirmed) => {
                t.window.end_unconfirmed();
                let name = t.name.clone();
                self.notify(Notice::SentUnconfirmed, Some(&name));
                self.finish_tx();
            }
            Some(Timeout::Accept) => self.abort_tx(
                Some(AbortReason::Timeout),
                Notice::SendAborted,
                Some("no answer from the peer within 5 minutes"),
            ),
            Some(Timeout::Ack) => self.abort_tx(
                Some(AbortReason::Timeout),
                Notice::SendAborted,
                Some("the receiver stopped acknowledging chunks"),
            ),
            Some(Timeout::Complete) => self.abort_tx(
                Some(AbortReason::Timeout),
                Notice::SendAborted,
                Some("the receiver did not confirm the end of the file"),
            ),
        }
    }
}

fn remember_reflexive(into: &mut HashSet<String>, line: &str) {
    if let Some(address) = candidates::reflexive_address(line)
        && into.len() < MAX_REFLEXIVE_ADDRESSES
    {
        into.insert(address);
    }
}
