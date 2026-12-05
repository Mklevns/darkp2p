//! The room's WebSocket relay budget as the server counts it: every binary
//! frame relayed in either direction, from the `ready` snapshot onwards.

use crate::constants::*;

const MAX_SAFE: u64 = 9_007_199_254_740_991;
pub const FALLBACK_CAP_FREE: u64 = 50 * 1024 * 1024;
pub const FALLBACK_CAP_PRO: u64 = 500 * 1024 * 1024;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RelayBudget {
    cap: u64,
    remaining: u64,
}

impl RelayBudget {
    /// None for figures the web client would refuse: missing, negative,
    /// fractional, or remaining above the cap.
    pub fn of(cap: Option<i64>, remaining: Option<i64>) -> Option<RelayBudget> {
        let cap = u64::try_from(cap?).ok().filter(|c| *c <= MAX_SAFE)?;
        let remaining = u64::try_from(remaining?).ok().filter(|r| *r <= cap)?;
        Some(RelayBudget { cap, remaining })
    }

    /// From a `ready` message; a server too old to send figures gets a fresh
    /// room at the default caps.
    pub fn from_ready(cap: Option<i64>, remaining: Option<i64>, pro: bool) -> RelayBudget {
        Self::of(cap, remaining).unwrap_or_else(|| {
            let cap = if pro {
                FALLBACK_CAP_PRO
            } else {
                FALLBACK_CAP_FREE
            };
            RelayBudget {
                cap,
                remaining: cap,
            }
        })
    }

    pub fn cap(&self) -> u64 {
        self.cap
    }

    pub fn remaining(&self) -> u64 {
        self.remaining
    }

    pub fn charge(&mut self, bytes: u64) {
        self.remaining = self.remaining.saturating_sub(bytes);
    }

    /// The server said the budget is spent.
    pub fn exhaust(&mut self) {
        self.remaining = 0;
    }

    pub fn fits(&self, size: u64, chunk_size: u64) -> bool {
        wire_bytes(size, chunk_size) <= u128::from(self.remaining)
    }

    /// Too little left for even the key handshake: the relay is not attempted.
    pub fn below_handshake_minimum(&self) -> bool {
        self.remaining < RELAY_MIN_REMAINING
    }
}

/// Relay bytes a file of `size` bytes uses: every chunk plus its frame
/// overhead, the receiver's acks (one per 64 chunks) and the meta, done and
/// complete frames.
pub fn wire_bytes(size: u64, chunk_size: u64) -> u128 {
    let size = u128::from(size);
    let chunk = u128::from(chunk_size.max(1));
    let chunks = size.div_ceil(chunk);
    let acks = chunks.div_ceil(u128::from(ACK_EVERY)) + 1;
    let overhead = FRAME_OVERHEAD as u128;
    size + chunks * overhead + acks * (overhead + 32) + u128::from(RELAY_CTRL_RESERVE)
}
