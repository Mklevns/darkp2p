//! The signaling WebSocket: dialed directly or through SOCKS5h, TLS by rustls
//! (ring, Mozilla's roots), and the server's own origin in `Origin`.

use std::io;
use std::sync::{Arc, OnceLock};
use std::time::Duration;

use tokio::net::TcpStream;
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
use tokio_tungstenite::tungstenite::http::HeaderValue;
use tokio_tungstenite::tungstenite::protocol::WebSocketConfig;
use tokio_tungstenite::tungstenite::{self, Error as WsError};
use tokio_tungstenite::{Connector, MaybeTlsStream, WebSocketStream};

use protocol::signaling::ClientMessage;

use crate::endpoint::{NetworkProfile, ServerEndpoint};
use crate::socks;

pub type WsStream = WebSocketStream<MaybeTlsStream<TcpStream>>;

/// One value for every install: no library or OS version.
pub const USER_AGENT: &str = "darkp2p-desktop";

/// TCP and TLS on the clearnet; Tor has its own, longer, limit.
pub const CLEARNET_CONNECT_TIMEOUT: Duration = Duration::from_secs(20);

/// The largest message accepted from the server. Its own messages are at most
/// an SDP of 32 KB in JSON; relay frames are a 16 000-byte chunk plus headers.
pub const MAX_MESSAGE: usize = 256 * 1024;

#[derive(Debug)]
pub enum ConnectError {
    /// The server answered the upgrade with this HTTP status (403: Origin, 429: rate limit).
    Http(u16),
    Network(io::Error),
}

impl std::fmt::Display for ConnectError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Http(code) => write!(f, "the server refused the connection (HTTP {code})"),
            Self::Network(e) => write!(f, "network error: {e}"),
        }
    }
}

impl std::error::Error for ConnectError {}

/// Opens the signaling socket to `endpoint` on `profile`.
pub async fn connect(
    endpoint: &ServerEndpoint,
    profile: &NetworkProfile,
) -> Result<WsStream, ConnectError> {
    let tcp = dial(endpoint, profile)
        .await
        .map_err(ConnectError::Network)?;

    let mut request = endpoint
        .web_socket_url()
        .into_client_request()
        .map_err(|e| ConnectError::Network(io::Error::other(e)))?;
    let headers = request.headers_mut();
    headers.insert(
        "Origin",
        HeaderValue::from_str(endpoint.origin())
            .map_err(|e| ConnectError::Network(io::Error::other(e)))?,
    );
    headers.insert("User-Agent", HeaderValue::from_static(USER_AGENT));

    let connector = if endpoint.is_tls() {
        Connector::Rustls(tls_config().clone())
    } else {
        Connector::Plain
    };
    let config = WebSocketConfig::default()
        .max_message_size(Some(MAX_MESSAGE))
        .max_frame_size(Some(MAX_MESSAGE));
    let handshake = tokio_tungstenite::client_async_tls_with_config(
        request,
        tcp,
        Some(config),
        Some(connector),
    );
    let limit = match profile {
        NetworkProfile::Clearnet => CLEARNET_CONNECT_TIMEOUT,
        NetworkProfile::Tor { .. } => socks::CONNECT_TIMEOUT,
    };
    match tokio::time::timeout(limit, handshake).await {
        Err(_) => Err(timed_out()),
        Ok(Ok((ws, _response))) => Ok(ws),
        Ok(Err(WsError::Http(response))) => Err(ConnectError::Http(response.status().as_u16())),
        Ok(Err(WsError::Io(e))) => Err(ConnectError::Network(e)),
        Ok(Err(e)) => Err(ConnectError::Network(io::Error::other(e))),
    }
}

fn timed_out() -> ConnectError {
    ConnectError::Network(io::Error::new(io::ErrorKind::TimedOut, "connect timed out"))
}

/// A TCP stream to the server: directly, or through the Tor proxy by name.
pub(crate) async fn dial(
    endpoint: &ServerEndpoint,
    profile: &NetworkProfile,
) -> io::Result<TcpStream> {
    if !endpoint.allows(profile) {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "an onion server is reached through Tor only",
        ));
    }
    let (host, port) = endpoint.host_port();
    let tcp = match profile {
        NetworkProfile::Clearnet => tokio::time::timeout(
            CLEARNET_CONNECT_TIMEOUT,
            TcpStream::connect((host.as_str(), port)),
        )
        .await
        .map_err(|_| io::Error::new(io::ErrorKind::TimedOut, "connect timed out"))??,
        NetworkProfile::Tor { socks, isolation } => {
            socks::connect(*socks, &host, port, isolation.as_deref()).await?
        }
    };
    tcp.set_nodelay(true)?;
    Ok(tcp)
}

/// One client configuration for the process: TLS 1.2 and 1.3, Mozilla's roots, no client auth.
pub(crate) fn tls_config() -> &'static Arc<rustls::ClientConfig> {
    static CONFIG: OnceLock<Arc<rustls::ClientConfig>> = OnceLock::new();
    CONFIG.get_or_init(|| {
        let roots = rustls::RootCertStore {
            roots: webpki_roots::TLS_SERVER_ROOTS.to_vec(),
        };
        // ring, not aws-lc-rs: aws-lc carries OpenSSL-licensed C (deny.toml
        // allows permissive licences only) and a cmake build. rustls marks
        // ring's provider deprecated for its lack of post-quantum key
        // exchange; X25519 is what the server negotiates today.
        #[allow(deprecated)]
        let provider = Arc::new(rustls::crypto::ring::default_provider());
        Arc::new(
            rustls::ClientConfig::builder_with_provider(provider)
                .with_safe_default_protocol_versions()
                // ring supports every default version: this cannot fail.
                .unwrap_or_else(|e| panic!("rustls with ring: {e}"))
                .with_root_certificates(roots)
                .with_no_client_auth(),
        )
    })
}

/// How the server closed (or failed) the socket, as the room machine sees it.
pub fn close_code(frame: Option<&tungstenite::protocol::CloseFrame>) -> u16 {
    frame.map_or(1005, |f| u16::from(f.code))
}

/// server.js closes a socket (1008) that sends an offer or answer over this...
pub const MAX_SDP_BYTES: usize = 32 * 1024;
/// ...or more offers and answers than this in one pairing...
pub const MAX_SDP_PER_PAIRING: u32 = 20;
/// ...or a candidate whose candidate, sdpMid and usernameFragment together are over this.
pub const MAX_CANDIDATE_BYTES: usize = 2048;

/// What to do with an outgoing signaling message.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Verdict {
    Send,
    /// A candidate the server would refuse: leave it out; others still go.
    DropCandidate,
    /// An offer or answer the server would refuse: this WebRTC attempt is
    /// over, and the room falls back to the relay instead of losing its socket.
    FailWebRtc,
}

/// Keeps what this side sends within server.js's signaling caps, so a large
/// SDP never costs the room its signaling socket.
#[derive(Debug, Default)]
pub struct SignalBudget {
    sdp_sent: u32,
}

impl SignalBudget {
    /// A new pairing (`ready`): the server counts afresh.
    pub fn reset(&mut self) {
        self.sdp_sent = 0;
    }

    pub fn check(&mut self, msg: &ClientMessage) -> Verdict {
        match msg {
            ClientMessage::Offer { sdp } | ClientMessage::Answer { sdp } => {
                if sdp.len() > MAX_SDP_BYTES || self.sdp_sent >= MAX_SDP_PER_PAIRING {
                    return Verdict::FailWebRtc;
                }
                self.sdp_sent += 1;
                Verdict::Send
            }
            ClientMessage::Candidate {
                candidate, sdp_mid, ..
            } => {
                if candidate.len() + sdp_mid.as_ref().map_or(0, String::len) > MAX_CANDIDATE_BYTES {
                    Verdict::DropCandidate
                } else {
                    Verdict::Send
                }
            }
            ClientMessage::Join { .. } | ClientMessage::WsFallback => Verdict::Send,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_budget_keeps_within_the_server_caps() {
        let mut b = SignalBudget::default();
        let offer = |n: usize| ClientMessage::Offer { sdp: "v".repeat(n) };
        assert_eq!(b.check(&offer(MAX_SDP_BYTES + 1)), Verdict::FailWebRtc);
        for _ in 0..MAX_SDP_PER_PAIRING {
            assert_eq!(b.check(&offer(MAX_SDP_BYTES)), Verdict::Send);
        }
        assert_eq!(
            b.check(&ClientMessage::Answer { sdp: "v".into() }),
            Verdict::FailWebRtc
        );
        b.reset();
        assert_eq!(b.check(&offer(10)), Verdict::Send);
        let cand = |n: usize, mid: Option<&str>| ClientMessage::Candidate {
            candidate: "c".repeat(n),
            sdp_mid: mid.map(str::to_owned),
            sdp_mline_index: Some(0),
        };
        assert_eq!(b.check(&cand(MAX_CANDIDATE_BYTES, None)), Verdict::Send);
        assert_eq!(
            b.check(&cand(MAX_CANDIDATE_BYTES, Some("0"))),
            Verdict::DropCandidate
        );
        assert_eq!(b.check(&ClientMessage::WsFallback), Verdict::Send);
    }
}
