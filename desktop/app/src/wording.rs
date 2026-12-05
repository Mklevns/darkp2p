//! What the room's state and notices look like: the page's badge words
//! ("TUNNEL: DIRECT P2P (STUN)", "IP MASKED FROM PEER") and short activity
//! lines. A notice's detail (a file name or a number) is shown only in the
//! window, never in a notification (see `os_integration::notify`).

use os_integration::notify::Alert;
use protocol::room::{FatalReason, IpExposure, Notice, RoomEvent, RoomState, Transport};
use protocol::sas::SafetyNumber;
use serde::Serialize;

/// A badge: its text and its style (`""`, `ok`, `warn`, `accent`, `err`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Badge {
    pub text: String,
    pub class: &'static str,
}

fn badge(text: &str, class: &'static str) -> Badge {
    Badge {
        text: text.to_owned(),
        class,
    }
}

fn tunnel(t: Transport) -> Badge {
    match t {
        Transport::Direct => badge("TUNNEL: DIRECT P2P (STUN)", "ok"),
        Transport::Turn => badge("TUNNEL: PRO TURN RELAY", "accent"),
        Transport::WsRelay => badge("TUNNEL: E2E WS RELAY", "accent"),
    }
}

fn ip(e: IpExposure) -> Badge {
    match e {
        IpExposure::Masked => badge("IP MASKED FROM PEER", "ok"),
        IpExposure::Exposed => badge("IP EXPOSED TO PEER", "warn"),
        IpExposure::Unverified => badge("IP STATUS: UNVERIFIED", ""),
    }
}

/// The room's two badges, the safety number's, and the drop zone's label.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct StatusView {
    pub tunnel: Badge,
    pub ip: Badge,
    pub safety: Option<Badge>,
    pub label: String,
    /// The tunnel failed and only "Reconnect" restores it.
    pub can_reconnect: bool,
    /// The server paused the relay for idleness: "Resume" restarts it.
    pub can_resume_relay: bool,
}

pub fn status(state: &RoomState) -> StatusView {
    let standby = || badge("TUNNEL: STANDBY", "");
    let waiting = || badge("IP STATUS: WAITING FOR PEER", "");
    let (tunnel_badge, ip_badge, label): (Badge, Badge, &str) = match state {
        RoomState::Connecting {
            reconnecting: false,
            ..
        } => (standby(), waiting(), "CONNECTING TO THE SERVER..."),
        RoomState::Connecting {
            reconnecting: true, ..
        } => (
            badge("TUNNEL: INTERRUPTED", "warn"),
            badge("IP STATUS: RECONNECTING", ""),
            "RECONNECTING...",
        ),
        RoomState::WaitingForPeer => (standby(), waiting(), "WAITING FOR PEER HANDSHAKE..."),
        RoomState::Negotiating { .. } => (standby(), waiting(), "NEGOTIATING THE TUNNEL..."),
        RoomState::Verifying { transport, .. } => {
            (tunnel(*transport), waiting(), "VERIFYING THE ROOM KEY...")
        }
        RoomState::Ready(r) => (
            tunnel(r.transport),
            ip(r.ip),
            if r.transport == Transport::WsRelay {
                "DROP FILES HERE OR CLICK TO SELECT (WS RELAY)"
            } else {
                "DROP FILES HERE OR CLICK TO SELECT"
            },
        ),
        RoomState::Interrupted { .. } => (
            badge("TUNNEL: INTERRUPTED", "warn"),
            badge("IP STATUS: RECONNECTING", ""),
            "TUNNEL INTERRUPTED",
        ),
        RoomState::RelayBusy => (
            badge("TUNNEL: CLOSED", "warn"),
            badge("IP STATUS: DISCONNECTED", ""),
            "RELAY BUSY: RETRYING SHORTLY",
        ),
        RoomState::RelayIdle => (
            badge("TUNNEL: CLOSED", "warn"),
            badge("IP STATUS: DISCONNECTED", ""),
            "RELAY PAUSED WHILE IDLE",
        ),
        RoomState::RelayExhausted { .. } => (
            badge("TUNNEL: CLOSED", "warn"),
            badge("IP STATUS: DISCONNECTED", ""),
            "RELAY ALLOWANCE USED UP",
        ),
        RoomState::KeyMismatch => (
            badge("TUNNEL: CLOSED", "err"),
            badge("IP STATUS: DISCONNECTED", ""),
            "KEY MISMATCH: THE TWO LINKS DIFFER",
        ),
        RoomState::PeerOutdated => (
            badge("TUNNEL: CLOSED", "err"),
            badge("IP STATUS: DISCONNECTED", ""),
            "THE PEER'S APP IS TOO OLD",
        ),
        RoomState::SafetyCheckFailed => (
            badge("TUNNEL: CLOSED", "err"),
            badge("IP STATUS: DISCONNECTED", ""),
            "SAFETY CHECK FAILED: DO NOT SEND",
        ),
        RoomState::RoomFull => (
            badge("TUNNEL: CLOSED", "warn"),
            badge("IP STATUS: DISCONNECTED", ""),
            "ROOM FULL: TWO PEERS ARE ALREADY IN IT",
        ),
        RoomState::Fatal(FatalReason::OriginRejected) => (
            badge("TUNNEL: CLOSED", "err"),
            badge("IP STATUS: DISCONNECTED", ""),
            "THE SERVER REFUSED THIS APP",
        ),
        RoomState::Fatal(FatalReason::InvalidRoom) => (
            badge("TUNNEL: CLOSED", "err"),
            badge("IP STATUS: DISCONNECTED", ""),
            "NOT A VALID ROOM",
        ),
    };
    let safety = match state {
        RoomState::Ready(r) => r.safety_number.as_ref().map(|s| match s {
            SafetyNumber::Shown(n) => badge(&format!("SAFETY NUMBER: {n}"), "ok"),
            SafetyNumber::PeerTooOld => badge("SAFETY NUMBER: PEER'S APP TOO OLD", "accent"),
            SafetyNumber::Renewed => badge("SAFETY NUMBER: RECONNECT BOTH SIDES", "accent"),
        }),
        RoomState::SafetyCheckFailed => Some(badge("SAFETY NUMBER: FAILED", "err")),
        _ => None,
    };
    StatusView {
        tunnel: tunnel_badge,
        ip: ip_badge,
        safety,
        label: label.to_owned(),
        can_reconnect: matches!(
            state,
            RoomState::Interrupted {
                can_reconnect: true,
                ..
            }
        ),
        can_resume_relay: matches!(state, RoomState::RelayIdle),
    }
}

/// One activity line.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct LogLine {
    pub text: String,
    /// `""`, `ok` or `err`.
    pub class: &'static str,
}

/// The activity line for a notice, or None for one that only changes state.
pub fn log_line(event: &RoomEvent) -> Option<LogLine> {
    let d = event.detail.as_deref().unwrap_or("");
    let (text, class): (String, &'static str) = match event.notice {
        Notice::SignalingConnected => ("Connected to the server.".into(), ""),
        Notice::SignalingLost => ("Lost the server: reconnecting.".into(), "err"),
        Notice::SignalingLostTunnelUp => (
            "Lost the server; the tunnel to the peer is still up.".into(),
            "",
        ),
        Notice::SignalingRestored => ("Back on the server.".into(), "ok"),
        Notice::Rejoining => ("Rejoining the room.".into(), ""),
        Notice::PeerDetected => ("Peer detected: setting up the tunnel.".into(), "ok"),
        Notice::PeerLeft => ("The peer left the room.".into(), "err"),
        Notice::PeerSignalingAway => (
            "The peer lost the server; the tunnel is still up.".into(),
            "",
        ),
        Notice::KeptTunnel => ("Kept the existing tunnel.".into(), ""),
        Notice::RoomFull => (
            "The room is full: two peers are already in it.".into(),
            "err",
        ),
        Notice::ServerError => ("The server reported an error.".into(), "err"),
        Notice::OriginRejected => ("The server refused this app's origin.".into(), "err"),
        Notice::TunnelOpen => ("Tunnel open.".into(), "ok"),
        Notice::TunnelClosed => ("Tunnel closed.".into(), ""),
        Notice::TunnelDisconnected => ("The tunnel dropped: reconnecting.".into(), "err"),
        Notice::TunnelFailed => ("The tunnel failed.".into(), "err"),
        Notice::WebRtcTimeout => (
            "Direct connection timed out: using the encrypted relay.".into(),
            "",
        ),
        Notice::WebRtcFailed => (
            "Direct connection failed: using the encrypted relay.".into(),
            "",
        ),
        Notice::RelayActive => ("Encrypted WebSocket relay active.".into(), ""),
        Notice::RelayActiveHideIpNoPro => (
            "Hide my IP without a Pro token: using the encrypted WebSocket relay instead of TURN."
                .into(),
            "",
        ),
        Notice::RelayClosed => ("Relay closed.".into(), ""),
        Notice::RelayBusy => ("The relay is busy: retrying shortly.".into(), "err"),
        Notice::RelayIdle => ("The relay was paused while idle.".into(), ""),
        Notice::RelayExhausted => ("This room's relay allowance is used up.".into(), "err"),
        Notice::KeyVerified => (
            "Room key verified: the peer holds the same link.".into(),
            "ok",
        ),
        Notice::KeyMismatch => (
            "Key mismatch: the peer opened a different link. Nothing was sent.".into(),
            "err",
        ),
        Notice::PeerOutdated => ("The peer's app is too old for this room.".into(), "err"),
        Notice::SessionUnconfirmed => ("Waiting for the peer to confirm the session.".into(), ""),
        Notice::SessionRenewed => ("Session renewed.".into(), ""),
        Notice::SafetyNumber => (
            format!(
                "Safety number: {d}. Compare it with your peer by voice or another channel than the link's."
            ),
            "ok",
        ),
        Notice::SafetyNumberChanged => (
            format!("New session: the safety number is now {d}. Compare it again with your peer."),
            "err",
        ),
        Notice::SafetyNumberPeerTooOld => (
            "No safety number: the peer's page or app does not offer one yet.".into(),
            "",
        ),
        Notice::SafetyNumberRenewed => (
            "No safety number for this session (it was renewed). Reconnect both sides to get one."
                .into(),
            "",
        ),
        Notice::SafetyCheckFailed => (
            "Safety check failed: the peer's number does not match its commitment. Do not send."
                .into(),
            "err",
        ),
        Notice::Offered => (format!("Offered {d} to the peer."), ""),
        Notice::DoesNotFitRelay => (
            format!("{d} does not fit in this room's remaining relay allowance."),
            "err",
        ),
        Notice::FileTooLarge => (format!("{d} is too large to send."), "err"),
        Notice::Sending => (format!("Sending {d}."), ""),
        Notice::AwaitingConfirmation => ("Waiting for the peer to confirm.".into(), ""),
        Notice::Delivered => (format!("Delivered {d}."), "ok"),
        Notice::SentUnconfirmed => (
            format!("{d} was sent but the peer never confirmed it."),
            "err",
        ),
        Notice::NotSentDeclined => (format!("The peer declined {d}."), "err"),
        Notice::NotSentPeerBusy => ("The peer is busy with another file.".into(), "err"),
        Notice::NotSentTooLargeForPeer => {
            (format!("{d} is too large for the peer's device."), "err")
        }
        Notice::SendAborted => (format!("Sending {d} stopped."), "err"),
        Notice::SendInterrupted => (
            format!("The connection changed while sending {d}: it is sent again."),
            "",
        ),
        Notice::SendCancelled => (format!("Cancelled sending {d}."), ""),
        Notice::ReceiverAborted => (format!("The peer stopped receiving {d}."), "err"),
        Notice::ChatFrameRefused => ("A chat message was refused.".into(), "err"),
        Notice::IncomingOffer => (format!("Incoming: {d}."), ""),
        Notice::DeclinedBusy => ("Declined a second file while one is arriving.".into(), ""),
        Notice::Receiving => (format!("Receiving {d}."), ""),
        Notice::Saved => (format!("Saved {d}."), "ok"),
        Notice::ReceiveAborted => (format!("Receiving {d} stopped."), "err"),
        Notice::ReceiveInterrupted => (
            "The connection changed while receiving: waiting for the peer to send again.".into(),
            "",
        ),
        Notice::SenderAborted => (format!("The peer stopped sending {d}."), "err"),
        Notice::FrameRefused => ("A frame was refused: it did not decrypt.".into(), "err"),
    };
    Some(LogLine { text, class })
}

/// The notification a notice deserves, if any. The name is the notice's
/// detail; `notify::text` decides whether it is shown.
pub fn alert(event: &RoomEvent) -> Option<Alert> {
    let name = || event.detail.clone().unwrap_or_default();
    match event.notice {
        Notice::IncomingOffer => Some(Alert::Offered { name: name() }),
        Notice::Saved => Some(Alert::Saved { name: name() }),
        Notice::Delivered => Some(Alert::Delivered { name: name() }),
        Notice::PeerDetected => Some(Alert::PeerJoined),
        Notice::SendAborted
        | Notice::ReceiverAborted
        | Notice::SentUnconfirmed
        | Notice::ReceiveAborted
        | Notice::SenderAborted
        | Notice::SafetyCheckFailed
        | Notice::KeyMismatch => Some(Alert::Failed),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use protocol::room::Ready;

    fn ready(transport: Transport, ip: IpExposure, sas: Option<SafetyNumber>) -> RoomState {
        RoomState::Ready(Ready {
            transport,
            ip,
            relay_cap: None,
            relay_remaining: None,
            peer_signaling_away: false,
            hide_ip_via_relay: false,
            chat: true,
            relayed_on_same_network: false,
            safety_number: sas,
        })
    }

    #[test]
    fn badges_use_the_page_words() {
        let s = status(&ready(
            Transport::Direct,
            IpExposure::Exposed,
            Some(SafetyNumber::Shown("123 456".into())),
        ));
        assert_eq!(s.tunnel, badge("TUNNEL: DIRECT P2P (STUN)", "ok"));
        assert_eq!(s.ip, badge("IP EXPOSED TO PEER", "warn"));
        assert_eq!(s.safety, Some(badge("SAFETY NUMBER: 123 456", "ok")));
        let s = status(&ready(Transport::WsRelay, IpExposure::Masked, None));
        assert_eq!(s.tunnel.text, "TUNNEL: E2E WS RELAY");
        assert_eq!(s.ip.text, "IP MASKED FROM PEER");
        assert!(s.label.ends_with("(WS RELAY)"));
        assert_eq!(
            status(&RoomState::WaitingForPeer).tunnel.text,
            "TUNNEL: STANDBY"
        );
        let s = status(&RoomState::Interrupted {
            transport: Transport::Turn,
            can_reconnect: true,
        });
        assert!(s.can_reconnect && !s.can_resume_relay);
        assert!(status(&RoomState::RelayIdle).can_resume_relay);
        assert_eq!(
            status(&RoomState::SafetyCheckFailed).safety,
            Some(badge("SAFETY NUMBER: FAILED", "err"))
        );
    }

    #[test]
    fn notices_and_alerts() {
        let ev = |notice, detail: Option<&str>| RoomEvent {
            notice,
            detail: detail.map(str::to_owned),
        };
        let saved = ev(Notice::Saved, Some("a.pdf"));
        assert_eq!(log_line(&saved).unwrap().text, "Saved a.pdf.");
        assert_eq!(
            alert(&saved),
            Some(Alert::Saved {
                name: "a.pdf".into()
            })
        );
        assert_eq!(alert(&ev(Notice::TunnelOpen, None)), None);
        let sas = ev(Notice::SafetyNumber, Some("123 456"));
        assert!(
            log_line(&sas)
                .unwrap()
                .text
                .starts_with("Safety number: 123 456.")
        );
    }
}
