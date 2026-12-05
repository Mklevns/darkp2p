//! Which ICE candidates may be signaled, and what they reveal.

/// How ICE candidates are gathered and signaled.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IceMode {
    /// Direct P2P: every candidate is signaled, so the peer learns local and public addresses.
    All,
    /// Hide my IP: TURN relay candidates only.
    Relay,
}

/// Candidates signaled per pairing. The server closes the socket above 200.
pub const MAX_CANDIDATES_PER_PAIRING: usize = 150;

fn tokens(line: &str) -> Vec<&str> {
    line.split_whitespace().collect()
}

fn after<'a>(tokens: &[&'a str], word: &str) -> &'a str {
    match tokens.iter().position(|t| *t == word) {
        Some(i) if i + 1 < tokens.len() => tokens[i + 1],
        _ => "",
    }
}

/// Whether signaling this candidate reveals one of our real addresses. Port of
/// the page's `candidateExposesIp`: the parsed fields win where given, the
/// candidate line is read otherwise. Anything unreadable counts as exposing:
/// the IP status must never say "masked" on a guess.
pub fn exposes_ip(
    line: Option<&str>,
    kind: Option<&str>,
    address: Option<&str>,
    related_address: Option<&str>,
) -> bool {
    let t = tokens(line.unwrap_or(""));
    let kind = kind
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| after(&t, "typ"));
    let addr = address
        .filter(|s| !s.is_empty())
        .unwrap_or(if t.len() >= 6 { t[4] } else { "" });
    match kind {
        "host" => addr.is_empty() || !addr.to_lowercase().ends_with(".local"),
        "relay" => {
            // A relay candidate's own address is the TURN server's. Its related
            // address is ours unless it is blanked.
            let raddr = related_address
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| after(&t, "raddr"));
            !raddr.is_empty() && raddr != "0.0.0.0" && raddr != "::"
        }
        // srflx, prflx, or a type we cannot read.
        _ => true,
    }
}

/// The public address in a server-reflexive candidate line: what a STUN server
/// saw, the router's address. None for any other line. Two peers that report
/// the same one are behind the same router.
pub fn reflexive_address(line: &str) -> Option<String> {
    let t = tokens(line);
    if t.len() < 6 || after(&t, "typ") != "srflx" {
        return None;
    }
    Some(t[4].to_lowercase())
}

/// The candidate line to signal, or None to drop it. [`IceMode::All`] signals
/// everything unchanged. [`IceMode::Relay`] signals only `typ relay` candidates
/// and blanks their related address, whatever the WebRTC library put there.
pub fn to_signal(line: &str, mode: IceMode) -> Option<String> {
    if line.trim().is_empty() {
        return None;
    }
    if mode == IceMode::All {
        return Some(line.to_owned());
    }
    let mut t: Vec<String> = line.split_whitespace().map(str::to_owned).collect();
    let typ = t.iter().position(|x| x == "typ")?;
    if t.get(typ + 1).map(String::as_str) != Some("relay") {
        return None;
    }
    for (word, blank) in [("raddr", "0.0.0.0"), ("rport", "0")] {
        if let Some(i) = t.iter().position(|x| x == word) {
            *t.get_mut(i + 1)? = blank.to_owned();
        }
    }
    let out = t.join(" ");
    (!exposes_ip(Some(&out), None, None, None)).then_some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn relay_mode_signals_only_blanked_relay_candidates() {
        let relay = "candidate:3 1 udp 41885439 198.51.100.9 49200 typ relay raddr 203.0.113.7 rport 61000 generation 0";
        assert_eq!(
            to_signal(relay, IceMode::Relay).as_deref(),
            Some(
                "candidate:3 1 udp 41885439 198.51.100.9 49200 typ relay raddr 0.0.0.0 rport 0 generation 0"
            )
        );
        assert_eq!(
            to_signal("candidate:1 1 udp 1 192.168.1.2 5 typ host", IceMode::Relay),
            None
        );
        assert_eq!(
            to_signal(
                "candidate:3 1 udp 1 198.51.100.9 5 typ relay raddr",
                IceMode::Relay
            ),
            None
        );
        assert_eq!(to_signal("  ", IceMode::All), None);
        assert_eq!(
            to_signal("candidate:1 1 udp 1 192.168.1.2 5 typ host", IceMode::All).as_deref(),
            Some("candidate:1 1 udp 1 192.168.1.2 5 typ host")
        );
    }

    #[test]
    fn reflexive_addresses() {
        assert_eq!(
            reflexive_address(
                "candidate:2 1 udp 1 203.0.113.7 61000 typ srflx raddr 10.0.0.2 rport 5"
            )
            .as_deref(),
            Some("203.0.113.7")
        );
        assert_eq!(
            reflexive_address("candidate:2 1 udp 1 203.0.113.7 61000 typ host"),
            None
        );
    }
}
