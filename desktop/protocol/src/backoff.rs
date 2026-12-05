//! Reconnect backoff for the signaling socket.

use crate::constants::*;

/// Delay before reconnect attempt `attempt` (0-based): 1 s doubling to a 30 s
/// cap, with ±20 % jitter so clients do not reconnect in lockstep. `rand` is
/// in [0, 1); anything else counts as 0.5.
pub fn reconnect_delay(attempt: i64, rand: f64) -> i64 {
    let n = if attempt > 0 { attempt.min(16) } else { 0 };
    let base = RECONNECT_MAX_MS.min(RECONNECT_BASE_MS << n);
    let r = if (0.0..1.0).contains(&rand) {
        rand
    } else {
        0.5
    };
    // Math.round: halves go up.
    (base as f64 * (0.8 + 0.4 * r) + 0.5).floor() as i64
}
