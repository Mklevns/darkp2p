//! The second line of the ICE policy, under the room machine's own.
//!
//! In relay mode (Hide my IP) the peer connection is built with
//! `iceTransportPolicy: relay`, so it gathers no host or server-reflexive
//! candidates; this filter also drops any local candidate that is not
//! `typ relay` before the machine sees it, and the machine
//! (`candidates::to_signal`) blanks the relay candidate's related address.
//! Either alone keeps the device's addresses out of signaling.

use protocol::candidates::IceMode;

/// The `typ` of a candidate line, if it has one.
pub fn candidate_type(line: &str) -> Option<&str> {
    let mut words = line.split_ascii_whitespace();
    while let Some(w) = words.next() {
        if w == "typ" {
            return words.next();
        }
    }
    None
}

/// Whether a candidate gathered here may be handed to the machine at all.
pub fn local_allowed(line: &str, mode: IceMode) -> bool {
    match mode {
        IceMode::All => !line.trim().is_empty(),
        IceMode::Relay => candidate_type(line) == Some("relay"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn relay_mode_passes_relay_candidates_only() {
        let host = "candidate:1 1 udp 2130706431 192.168.1.2 50000 typ host";
        let srflx = "candidate:2 1 udp 1694498815 203.0.113.7 50001 typ srflx raddr 192.168.1.2 rport 50000";
        let relay =
            "candidate:3 1 udp 16777215 198.51.100.9 49200 typ relay raddr 203.0.113.7 rport 61000";
        assert!(!local_allowed(host, IceMode::Relay));
        assert!(!local_allowed(srflx, IceMode::Relay));
        assert!(local_allowed(relay, IceMode::Relay));
        assert!(!local_allowed(
            "candidate:4 1 udp 1 x 1 typ",
            IceMode::Relay
        ));
        assert!(!local_allowed("garbage", IceMode::Relay));
        assert!(local_allowed(host, IceMode::All));
        assert!(!local_allowed(" ", IceMode::All));
        assert_eq!(candidate_type(srflx), Some("srflx"));
    }
}
