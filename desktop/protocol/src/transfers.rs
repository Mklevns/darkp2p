//! The two ends of one file transfer, ported from the web client's
//! `RxStateMachine` and `TxWindow` (and Android's ports of them). Time is
//! passed in, in milliseconds.
//!
//! Forward frames (sender to receiver): meta at seq 0, DATA 1..=N, done N+1,
//! and an abort takes the next seq. Replies (receiver to sender) use the same
//! transfer ID under the receiver's role, numbered 1, 2, 3, ...: accept,
//! decline, ack, complete or abort.

use crate::constants::{
    ACCEPT_TIMEOUT_MS, ACK_EVERY, ACK_STALL_MS, COMPLETE_TIMEOUT_MS, MAX_FILE_CHUNKS, TX_WINDOW,
};
use crate::ctrl::{AbortReason, Ctrl, DeclineReason, ProtocolError, ValidMeta};

fn integrity(message: String) -> ProtocolError {
    ProtocolError::integrity(message)
}

/// Where a received transfer is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RxPhase {
    Offered,
    Receiving,
    Verifying,
    Complete,
    Declined,
    Aborted,
}

impl RxPhase {
    pub fn wire(self) -> &'static str {
        match self {
            RxPhase::Offered => "offered",
            RxPhase::Receiving => "receiving",
            RxPhase::Verifying => "verifying",
            RxPhase::Complete => "complete",
            RxPhase::Declined => "declined",
            RxPhase::Aborted => "aborted",
        }
    }
}

/// The receiving side of one transfer.
#[derive(Debug, Clone)]
pub struct RxStateMachine {
    pub meta: ValidMeta,
    phase: RxPhase,
    expected_seq: u64,
    chunks: u64,
    bytes: u64,
    reply_seq: u64,
}

impl RxStateMachine {
    pub fn new(meta: ValidMeta) -> Self {
        Self {
            meta,
            phase: RxPhase::Offered,
            expected_seq: 1,
            chunks: 0,
            bytes: 0,
            reply_seq: 0,
        }
    }

    pub fn phase(&self) -> RxPhase {
        self.phase
    }
    pub fn expected_seq(&self) -> u64 {
        self.expected_seq
    }
    pub fn chunks(&self) -> u64 {
        self.chunks
    }
    pub fn bytes(&self) -> u64 {
        self.bytes
    }
    pub fn reply_seq(&self) -> u64 {
        self.reply_seq
    }

    pub fn active(&self) -> bool {
        matches!(
            self.phase,
            RxPhase::Offered | RxPhase::Receiving | RxPhase::Verifying
        )
    }

    pub fn next_reply_seq(&mut self) -> u64 {
        self.reply_seq += 1;
        self.reply_seq
    }

    fn expect_phase(&self, expected: RxPhase, what: &str) -> Result<(), ProtocolError> {
        if self.phase != expected {
            return Err(integrity(format!(
                "Unexpected {what} ({})",
                self.phase.wire()
            )));
        }
        Ok(())
    }

    pub fn accept(&mut self) -> Result<(), ProtocolError> {
        self.expect_phase(RxPhase::Offered, "accept")?;
        self.phase = RxPhase::Receiving;
        Ok(())
    }

    pub fn decline(&mut self) -> Result<(), ProtocolError> {
        self.expect_phase(RxPhase::Offered, "decline")?;
        self.phase = RxPhase::Declined;
        Ok(())
    }

    /// A DATA frame of `length` bytes. Returns the seq to acknowledge, or None
    /// when no ack is due.
    pub fn on_data(&mut self, seq: u64, length: usize) -> Result<Option<u64>, ProtocolError> {
        self.expect_phase(RxPhase::Receiving, "chunk")?;
        if seq != self.expected_seq {
            return Err(integrity(format!(
                "Out-of-order chunk (expected {}, got {seq})",
                self.expected_seq
            )));
        }
        if self.chunks >= self.meta.chunks {
            return Err(integrity("More chunks than announced".into()));
        }
        if length < 1 {
            return Err(integrity("Empty chunk".into()));
        }
        let bytes = self.bytes.saturating_add(length as u64);
        if bytes > self.meta.size {
            return Err(integrity("Chunk exceeds announced file size".into()));
        }
        self.expected_seq += 1;
        self.chunks += 1;
        self.bytes = bytes;
        Ok(self.chunks.is_multiple_of(ACK_EVERY).then_some(seq))
    }

    /// The `done` frame (`done` must be a [`Ctrl::Done`]; anything else is an
    /// integrity error). Returns the seq of the final acknowledgement, the last
    /// DATA seq, which is sent with `done: true`.
    pub fn on_done(&mut self, seq: u64, done: &Ctrl) -> Result<u64, ProtocolError> {
        self.expect_phase(RxPhase::Receiving, "done")?;
        if seq != self.expected_seq {
            return Err(integrity(format!(
                "Out-of-order done (expected {}, got {seq})",
                self.expected_seq
            )));
        }
        let Ctrl::Done { chunks, size } = done else {
            return Err(integrity("Not a done frame".into()));
        };
        let matches = *chunks == i64::try_from(self.chunks).ok()
            && *size == i64::try_from(self.meta.size).ok()
            && self.chunks == self.meta.chunks
            && self.bytes == self.meta.size;
        if !matches {
            return Err(integrity(format!(
                "Integrity mismatch (got {}/{} bytes)",
                self.bytes, self.meta.size
            )));
        }
        self.expected_seq += 1;
        self.phase = RxPhase::Verifying;
        Ok(self.chunks)
    }

    pub fn complete(&mut self) -> Result<(), ProtocolError> {
        self.expect_phase(RxPhase::Verifying, "complete")?;
        self.phase = RxPhase::Complete;
        Ok(())
    }

    /// An abort sent by the peer (forward direction).
    pub fn on_abort(&mut self, seq: u64) -> Result<(), ProtocolError> {
        if !self.active() {
            return Err(integrity(format!(
                "Unexpected abort ({})",
                self.phase.wire()
            )));
        }
        if seq != self.expected_seq {
            return Err(integrity(format!(
                "Out-of-order abort (expected {}, got {seq})",
                self.expected_seq
            )));
        }
        self.phase = RxPhase::Aborted;
        Ok(())
    }

    /// A local abort. True if the transfer was active, so the peer must be told.
    pub fn abort(&mut self) -> bool {
        if !self.active() {
            return false;
        }
        self.phase = RxPhase::Aborted;
        true
    }
}

/// Where a sent transfer is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TxPhase {
    Offered,
    Sending,
    AwaitingComplete,
    Delivered,
    /// Not a failure: done was acknowledged, only `complete` is missing.
    Unconfirmed,
    Declined,
    Aborted,
}

impl TxPhase {
    pub fn wire(self) -> &'static str {
        match self {
            TxPhase::Offered => "offered",
            TxPhase::Sending => "sending",
            TxPhase::AwaitingComplete => "awaiting-complete",
            TxPhase::Delivered => "delivered",
            TxPhase::Unconfirmed => "unconfirmed",
            TxPhase::Declined => "declined",
            TxPhase::Aborted => "aborted",
        }
    }
}

/// A reply the sender applied.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Reply {
    Accept,
    Decline,
    Ack,
    Complete,
    Abort,
}

impl Reply {
    pub fn wire(self) -> &'static str {
        match self {
            Reply::Accept => "accept",
            Reply::Decline => "decline",
            Reply::Ack => "ack",
            Reply::Complete => "complete",
            Reply::Abort => "abort",
        }
    }
}

/// A wait that ran out. [`Timeout::Unconfirmed`] is not a failure: done was
/// acknowledged, only `complete` is missing.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Timeout {
    Accept,
    Ack,
    Complete,
    Unconfirmed,
}

impl Timeout {
    pub fn wire(self) -> &'static str {
        match self {
            Timeout::Accept => "accept",
            Timeout::Ack => "ack",
            Timeout::Complete => "complete",
            Timeout::Unconfirmed => "unconfirmed",
        }
    }
}

/// The credit window and the waits of [`TxWindow`]; the defaults are the wire constants.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TxConfig {
    pub window: u64,
    pub accept_timeout_ms: i64,
    pub ack_stall_ms: i64,
    pub complete_timeout_ms: i64,
}

impl Default for TxConfig {
    fn default() -> Self {
        Self {
            window: TX_WINDOW,
            accept_timeout_ms: ACCEPT_TIMEOUT_MS,
            ack_stall_ms: ACK_STALL_MS,
            complete_timeout_ms: COMPLETE_TIMEOUT_MS,
        }
    }
}

/// The sending side of one transfer: the credit window and its timeouts.
#[derive(Debug, Clone)]
pub struct TxWindow {
    chunks: u64,
    config: TxConfig,
    phase: TxPhase,
    data_sent: u64,
    acked: u64,
    forward_seq: u64,
    expected_reply_seq: u64,
    since: i64,
    decline_reason: Option<DeclineReason>,
    abort_reason: Option<AbortReason>,
    done_acked: bool,
}

impl TxWindow {
    pub fn new(chunks: u64, now: i64, config: TxConfig) -> Result<Self, ProtocolError> {
        if chunks > MAX_FILE_CHUNKS {
            return Err(integrity("Invalid chunk count".into()));
        }
        Ok(Self {
            chunks,
            config,
            phase: TxPhase::Offered,
            data_sent: 0,
            acked: 0,
            forward_seq: 0,
            expected_reply_seq: 1,
            since: now,
            decline_reason: None,
            abort_reason: None,
            done_acked: false,
        })
    }

    pub fn chunks(&self) -> u64 {
        self.chunks
    }
    pub fn phase(&self) -> TxPhase {
        self.phase
    }
    pub fn data_sent(&self) -> u64 {
        self.data_sent
    }
    pub fn acked(&self) -> u64 {
        self.acked
    }
    /// The last forward seq used (0 = meta).
    pub fn forward_seq(&self) -> u64 {
        self.forward_seq
    }
    pub fn expected_reply_seq(&self) -> u64 {
        self.expected_reply_seq
    }
    /// Start of the current wait (accept, ack credit, complete).
    pub fn since(&self) -> i64 {
        self.since
    }
    pub fn decline_reason(&self) -> Option<DeclineReason> {
        self.decline_reason
    }
    pub fn abort_reason(&self) -> Option<AbortReason> {
        self.abort_reason
    }
    /// The receiver acknowledged done: every frame reached it.
    pub fn done_acked(&self) -> bool {
        self.done_acked
    }

    pub fn active(&self) -> bool {
        matches!(
            self.phase,
            TxPhase::Offered | TxPhase::Sending | TxPhase::AwaitingComplete
        )
    }

    pub fn in_flight(&self) -> u64 {
        self.data_sent - self.acked
    }

    pub fn can_send_data(&self) -> bool {
        self.phase == TxPhase::Sending
            && self.data_sent < self.chunks
            && self.in_flight() < self.config.window
    }

    pub fn next_data_seq(&mut self, now: i64) -> Result<u64, ProtocolError> {
        if !self.can_send_data() {
            return Err(integrity("No send credit".into()));
        }
        self.data_sent += 1;
        self.forward_seq = self.data_sent;
        if self.in_flight() >= self.config.window {
            // The window just filled.
            self.since = now;
        }
        Ok(self.data_sent)
    }

    pub fn done_seq(&mut self, now: i64) -> Result<u64, ProtocolError> {
        if self.phase != TxPhase::Sending || self.data_sent != self.chunks {
            return Err(integrity("done before all chunks were sent".into()));
        }
        self.phase = TxPhase::AwaitingComplete;
        self.since = now;
        self.forward_seq = self.chunks + 1;
        Ok(self.forward_seq)
    }

    /// A local abort: the forward seq for the abort frame, or None if the transfer already ended.
    pub fn abort_seq(&mut self, reason: AbortReason) -> Option<u64> {
        if !self.active() {
            return None;
        }
        self.phase = TxPhase::Aborted;
        self.abort_reason = Some(reason);
        self.forward_seq += 1;
        Some(self.forward_seq)
    }

    /// Applies a reply from the receiver; `msg` is None for a reply that is not
    /// a JSON object. The reply seq is consumed even when the reply is refused.
    pub fn on_reply(
        &mut self,
        seq: u64,
        msg: Option<&Ctrl>,
        now: i64,
    ) -> Result<Reply, ProtocolError> {
        if !self.active() {
            return Err(integrity(format!(
                "Reply to a finished transfer ({})",
                self.phase.wire()
            )));
        }
        if seq != self.expected_reply_seq {
            return Err(integrity(format!(
                "Out-of-order reply (expected {}, got {seq})",
                self.expected_reply_seq
            )));
        }
        self.expected_reply_seq += 1;
        let phase = self.phase;
        let bad = |what: &str| integrity(format!("Unexpected {what} ({})", phase.wire()));
        match msg {
            Some(Ctrl::Accept) => {
                if phase != TxPhase::Offered {
                    return Err(bad("accept"));
                }
                self.phase = TxPhase::Sending;
                self.since = now;
                Ok(Reply::Accept)
            }
            Some(Ctrl::Decline { reason }) => {
                if phase != TxPhase::Offered {
                    return Err(bad("decline"));
                }
                self.phase = TxPhase::Declined;
                self.decline_reason = Some(
                    DeclineReason::from_wire(reason.as_deref()).unwrap_or(DeclineReason::User),
                );
                Ok(Reply::Decline)
            }
            Some(&Ctrl::Ack {
                seq: ack,
                done,
                valid,
            }) => {
                if phase != TxPhase::Sending && phase != TxPhase::AwaitingComplete {
                    return Err(bad("ack"));
                }
                // A valid seq is a safe integer, so it fits; anything out of range is refused below.
                let ack = u64::try_from(ack)
                    .ok()
                    .filter(|a| valid && *a >= self.acked && *a <= self.data_sent);
                let Some(ack) = ack else {
                    return Err(integrity(format!(
                        "Invalid ack (acked {}, sent {})",
                        self.acked, self.data_sent
                    )));
                };
                if done {
                    if phase != TxPhase::AwaitingComplete || ack != self.chunks || self.done_acked {
                        return Err(integrity(format!(
                            "Unexpected final ack ({})",
                            phase.wire()
                        )));
                    }
                    self.done_acked = true;
                }
                if ack > self.acked {
                    self.acked = ack;
                    if phase == TxPhase::Sending {
                        self.since = now;
                    }
                }
                Ok(Reply::Ack)
            }
            Some(Ctrl::Complete) => {
                if phase != TxPhase::AwaitingComplete {
                    return Err(bad("complete"));
                }
                if !self.done_acked {
                    return Err(integrity("complete before the final ack".into()));
                }
                self.phase = TxPhase::Delivered;
                Ok(Reply::Complete)
            }
            Some(Ctrl::Abort { reason }) => {
                self.phase = TxPhase::Aborted;
                self.abort_reason = Some(
                    AbortReason::from_wire(reason.as_deref()).unwrap_or(AbortReason::Integrity),
                );
                Ok(Reply::Abort)
            }
            _ => Err(integrity("Unknown reply".into())),
        }
    }

    /// Which wait has run out at `now`, if any.
    pub fn timed_out(&self, now: i64) -> Option<Timeout> {
        let waited = now.saturating_sub(self.since);
        match self.phase {
            TxPhase::Offered if waited >= self.config.accept_timeout_ms => Some(Timeout::Accept),
            TxPhase::Sending
                if self.in_flight() >= self.config.window && waited >= self.config.ack_stall_ms =>
            {
                Some(Timeout::Ack)
            }
            TxPhase::AwaitingComplete if waited >= self.config.complete_timeout_ms => {
                Some(if self.done_acked {
                    Timeout::Unconfirmed
                } else {
                    Timeout::Complete
                })
            }
            _ => None,
        }
    }

    /// Ends a transfer whose done was acknowledged but whose `complete` never
    /// came (a timeout, or the peer closed). A neutral outcome: nothing is sent
    /// to the peer.
    pub fn end_unconfirmed(&mut self) -> bool {
        if self.phase != TxPhase::AwaitingComplete || !self.done_acked {
            return false;
        }
        self.phase = TxPhase::Unconfirmed;
        true
    }
}
