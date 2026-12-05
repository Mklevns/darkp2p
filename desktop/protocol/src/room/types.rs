//! What goes into the room machine, what comes out, and what the user sees.
//!
//! Descriptions (`Debug`) never show file contents, chat text, file names,
//! SDP, candidate lines or tokens.

use crate::candidates::IceMode;
use crate::ctrl::DeclineReason;
use crate::sas::SafetyNumber;
use crate::signaling::{ClientMessage, IceServer, ServerMessage};

/// Which of the two transports carries a frame.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ChannelKind {
    DataChannel,
    WsRelay,
}

/// A concrete channel: the WebRTC session or signaling socket a frame belongs to.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct ChannelRef {
    pub kind: ChannelKind,
    pub id: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SdpKind {
    Offer,
    Answer,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PcState {
    Connected,
    Disconnected,
    Failed,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum TimerId {
    Hello,
    Ice,
    RelayRetry,
    TxWatchdog,
    Stable,
    Reconnect,
}

/// Why a signaling socket ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CloseCause {
    Closed(u16),
    /// The WebSocket upgrade was refused: 403 is a wrong Origin (not retried), 429 a rate limit.
    HttpRejected(u16),
    NetworkError,
}

/// What the user chose on this device.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LocalPolicy {
    /// Always use the WebSocket relay.
    pub force_ws_relay: bool,
    /// Hide My IP: TURN only, or the WebSocket relay when the room has no TURN.
    pub hide_ip: bool,
    /// False in Tor mode: WebRTC is never started.
    pub web_rtc_available: bool,
    /// Offer chat to the peer. It is used only if the peer offers it too.
    pub chat: bool,
}

impl Default for LocalPolicy {
    fn default() -> Self {
        Self {
            force_ws_relay: false,
            hide_ip: false,
            web_rtc_available: true,
            chat: true,
        }
    }
}

/// Bytes in an input or effect: shown by length only.
#[derive(Clone, PartialEq, Eq, Default)]
pub struct Bytes(pub Vec<u8>);

impl std::fmt::Debug for Bytes {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{} bytes", self.0.len())
    }
}

impl From<Vec<u8>> for Bytes {
    fn from(v: Vec<u8>) -> Self {
        Self(v)
    }
}

impl std::ops::Deref for Bytes {
    type Target = [u8];
    fn deref(&self) -> &[u8] {
        &self.0
    }
}

/// Text that is never shown in a description: chat messages, file names, SDP.
#[derive(Clone, PartialEq, Eq, Default)]
pub struct Hidden(pub String);

impl std::fmt::Debug for Hidden {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("***")
    }
}

impl From<&str> for Hidden {
    fn from(s: &str) -> Self {
        Self(s.to_owned())
    }
}

impl From<String> for Hidden {
    fn from(s: String) -> Self {
        Self(s)
    }
}

impl std::ops::Deref for Hidden {
    type Target = str;
    fn deref(&self) -> &str {
        &self.0
    }
}

/// Everything that can happen to a room. Each is handled to completion, in arrival order.
#[derive(Debug, Clone, PartialEq)]
pub enum RoomInput {
    // ---- Signaling socket ----
    /// The socket is open and the host is ready to join.
    SignalingOpened {
        socket: u64,
    },
    SignalingClosed {
        socket: u64,
        cause: CloseCause,
    },
    Server {
        socket: u64,
        msg: ServerMessage,
    },

    // ---- Frames (either transport) ----
    Frame {
        channel: ChannelRef,
        bytes: Bytes,
    },
    /// The frame of [`RoomEffect::SendFrame`] with this token left the local send buffer.
    FrameSent {
        token: u64,
    },

    // ---- WebRTC session `pc` ----
    LocalSdp {
        pc: u64,
        kind: SdpKind,
        sdp: Hidden,
    },
    LocalCandidate {
        pc: u64,
        candidate: Hidden,
        sdp_mid: Option<String>,
        sdp_mline_index: Option<u16>,
    },
    PeerConnectionState {
        pc: u64,
        state: PcState,
    },
    DataChannelOpened {
        pc: u64,
    },
    DataChannelClosed {
        pc: u64,
    },
    /// The selected ICE route: true through TURN, false direct, None unknown.
    SelectedRoute {
        pc: u64,
        relay: Option<bool>,
    },
    WebRtcFailed {
        pc: u64,
    },

    TimerFired(TimerId),

    // ---- User ----
    SendFile {
        name: Hidden,
        size: u64,
        mime: String,
    },
    CancelSend,
    /// The user accepted the offer and the destination is open for writing.
    AcceptIncoming,
    DeclineIncoming(DeclineReason),
    CancelReceive,
    SetPolicy(LocalPolicy),
    /// Send a chat message. `local_id` is the host's own handle for it, echoed in the outcome.
    SendChat {
        local_id: u64,
        text: Hidden,
    },
    SetToken(Hidden),
    /// Resume a relay the server paused for idleness.
    ResumeRelay,
    /// Leave and rejoin on a new signaling socket (after a failed tunnel).
    Reconnect,

    // ---- File I/O results ----
    ChunkRead {
        transfer: u64,
        bytes: Bytes,
    },
    ChunkReadFailed {
        transfer: u64,
    },
    ChunkWritten {
        transfer: u64,
    },
    SinkCommitted {
        transfer: u64,
    },
    SinkFailed {
        transfer: u64,
    },
}

/// What the host must do, in order.
#[derive(Debug, Clone, PartialEq)]
pub enum RoomEffect {
    OpenSignaling {
        socket: u64,
    },
    CloseSignaling {
        socket: u64,
    },
    SendSignal {
        socket: u64,
        msg: ClientMessage,
    },

    /// Send one encrypted frame. Frames of one channel must leave in the order
    /// given. With `notify_token`, answer [`RoomInput::FrameSent`] once the
    /// frame has left the local send buffer (the sender's backpressure).
    SendFrame {
        channel: ChannelRef,
        bytes: Bytes,
        notify_token: Option<u64>,
    },

    StartWebRtc {
        pc: u64,
        initiator: bool,
        ice_servers: Vec<IceServer>,
        mode: IceMode,
    },
    ApplyRemoteSdp {
        pc: u64,
        kind: SdpKind,
        sdp: Hidden,
    },
    AddRemoteCandidate {
        pc: u64,
        candidate: Hidden,
        sdp_mid: Option<String>,
        sdp_mline_index: Option<u16>,
    },
    CloseWebRtc {
        pc: u64,
    },

    /// (Re)starts the timer; a running one is replaced.
    ArmTimer {
        id: TimerId,
        delay_ms: i64,
    },
    CancelTimer(TimerId),

    /// Read `length` bytes at `offset` of the file being sent; answer [`RoomInput::ChunkRead`].
    ReadChunk {
        transfer: u64,
        offset: u64,
        length: usize,
    },
    /// Append to the incoming file; answer [`RoomInput::ChunkWritten`].
    WriteChunk {
        transfer: u64,
        bytes: Bytes,
    },
    /// The file is complete and verified: make it durable and visible; answer [`RoomInput::SinkCommitted`].
    CommitSink {
        transfer: u64,
    },
    /// The incoming transfer ended without a verified file: delete what was written.
    DiscardSink {
        transfer: u64,
    },

    Notify(RoomEvent),

    /// A chat message from the peer, authenticated and in order.
    ChatReceived {
        text: Hidden,
    },
    /// The peer confirmed it received the message.
    ChatDelivered {
        local_id: u64,
    },
    /// The message was not sent, or its receipt can no longer arrive.
    ChatFailed {
        local_id: u64,
        reason: ChatFailure,
    },
}

/// Something to tell the user. `detail` is a file name, a number or a reason,
/// never a room ID, key or token; a description does not show it.
#[derive(Clone, PartialEq, Eq)]
pub struct RoomEvent {
    pub notice: Notice,
    pub detail: Option<String>,
}

impl std::fmt::Debug for RoomEvent {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self.detail {
            Some(_) => write!(f, "{:?}(***)", self.notice),
            None => write!(f, "{:?}", self.notice),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Notice {
    SignalingConnected,
    SignalingLost,
    SignalingLostTunnelUp,
    SignalingRestored,
    Rejoining,
    PeerDetected,
    PeerLeft,
    PeerSignalingAway,
    KeptTunnel,
    RoomFull,
    ServerError,
    OriginRejected,
    TunnelOpen,
    TunnelClosed,
    TunnelDisconnected,
    TunnelFailed,
    WebRtcTimeout,
    WebRtcFailed,
    RelayActive,
    RelayActiveHideIpNoPro,
    RelayClosed,
    RelayBusy,
    RelayIdle,
    RelayExhausted,
    KeyVerified,
    KeyMismatch,
    PeerOutdated,
    SessionUnconfirmed,
    SessionRenewed,
    /// detail: the number.
    SafetyNumber,
    /// A renewed session with the same peer got a different number. detail: the number.
    SafetyNumberChanged,
    SafetyNumberPeerTooOld,
    SafetyNumberRenewed,
    SafetyCheckFailed,
    Offered,
    DoesNotFitRelay,
    FileTooLarge,
    Sending,
    AwaitingConfirmation,
    Delivered,
    SentUnconfirmed,
    NotSentDeclined,
    NotSentPeerBusy,
    NotSentTooLargeForPeer,
    SendAborted,
    SendInterrupted,
    SendCancelled,
    ReceiverAborted,
    ChatFrameRefused,
    IncomingOffer,
    DeclinedBusy,
    Receiving,
    Saved,
    ReceiveAborted,
    ReceiveInterrupted,
    SenderAborted,
    FrameRefused,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ChatFailure {
    /// The peer does not offer chat, or no verified session is up.
    Unavailable,
    Empty,
    TooLong,
    /// Too many messages are waiting for their receipt.
    Busy,
    /// The room's WebSocket relay budget cannot carry it.
    NoRelayBudget,
    /// The session ended before the receipt arrived: the message may or may not have been read.
    SessionEnded,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Transport {
    Direct,
    Turn,
    WsRelay,
}

/// Whether the peer has learned one of this device's addresses. Once exposed, it stays exposed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IpExposure {
    Masked,
    Exposed,
    Unverified,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FatalReason {
    OriginRejected,
    InvalidRoom,
}

/// The room as the user interface sees it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RoomState {
    Connecting {
        attempt: u32,
        reconnecting: bool,
    },
    WaitingForPeer,
    Negotiating {
        mode: IceMode,
    },
    /// `unconfirmed`: the peer's hello arrived but it has not confirmed the session key.
    Verifying {
        transport: Transport,
        unconfirmed: bool,
    },
    /// The only state in which a file can be sent.
    Ready(Ready),
    /// `can_reconnect`: the tunnel failed and only a manual reconnect (or the peer asking for the relay) restores it.
    Interrupted {
        transport: Transport,
        can_reconnect: bool,
    },
    RelayBusy,
    RelayIdle,
    RelayExhausted {
        cap_bytes: Option<u64>,
        can_try_direct: bool,
        pro_would_raise: bool,
    },
    KeyMismatch,
    PeerOutdated,
    /// The peer revealed a safety-number nonce that does not match its commitment. Sticky until the next pairing.
    SafetyCheckFailed,
    RoomFull,
    Fatal(FatalReason),
}

/// [`RoomState::Ready`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Ready {
    pub transport: Transport,
    pub ip: IpExposure,
    pub relay_cap: Option<u64>,
    pub relay_remaining: Option<u64>,
    pub peer_signaling_away: bool,
    /// Hide My IP is on without TURN: the relay stands in. Pro unlocks TURN and a larger relay cap.
    pub hide_ip_via_relay: bool,
    /// Both peers offer chat.
    pub chat: bool,
    /// Not connected directly although both peers reported the same public
    /// address, so they are behind the same router and only something local
    /// kept them apart.
    pub relayed_on_same_network: bool,
    pub safety_number: Option<SafetyNumber>,
}

/// One direction's transfer, for display.
#[derive(Clone, PartialEq, Eq)]
pub struct TransferProgress {
    /// This side's number for the transfer: the `transfer` of its I/O
    /// effects, so a file store can tell a retry's jobs from stale ones.
    pub transfer: u64,
    pub name: String,
    pub size: u64,
    pub bytes_done: u64,
    pub phase: &'static str,
}

impl std::fmt::Debug for TransferProgress {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "TransferProgress({}/{} bytes, {})",
            self.bytes_done, self.size, self.phase
        )
    }
}
