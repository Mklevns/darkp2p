//! Where the server is and how this device reaches it.

use std::net::SocketAddr;

use protocol::link::{is_onion_origin, normalize_origin};

/// How this device reaches the server.
#[derive(Clone, PartialEq, Eq)]
pub enum NetworkProfile {
    /// Directly, with the system's own DNS.
    Clearnet,
    /// Only through a Tor SOCKS5 proxy, naming every destination by host name
    /// (SOCKS5h): no local DNS lookup and no UDP. WebRTC does not exist here.
    Tor {
        /// The proxy, as an address: reaching it needs no lookup either.
        socks: SocketAddr,
        /// Sent as the SOCKS username and password, so Tor
        /// (`IsolateSOCKSAuth`) puts each room on its own circuit.
        isolation: Option<String>,
    },
}

impl std::fmt::Debug for NetworkProfile {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Clearnet => f.write_str("Clearnet"),
            Self::Tor { socks, .. } => write!(f, "Tor({})", socks.port()),
        }
    }
}

impl NetworkProfile {
    pub fn is_tor(&self) -> bool {
        matches!(self, Self::Tor { .. })
    }
}

/// The URL and the Origin header for one server, from the origin part of a room link.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ServerEndpoint {
    origin: String,
}

impl ServerEndpoint {
    /// None unless `origin` is already a normalized origin (`RoomLink::origin` is).
    pub fn new(origin: &str) -> Option<Self> {
        (normalize_origin(origin).as_deref() == Some(origin)).then(|| Self {
            origin: origin.to_owned(),
        })
    }

    /// The Origin header: the server accepts the upgrade only from its own origin.
    pub fn origin(&self) -> &str {
        &self.origin
    }

    pub fn is_onion(&self) -> bool {
        is_onion_origin(&self.origin)
    }

    pub fn is_tls(&self) -> bool {
        self.origin.starts_with("https://")
    }

    /// The page's `${proto}//${location.host}/`: `/` of the same host, `wss` under https.
    pub fn web_socket_url(&self) -> String {
        let (scheme, authority) = self.split();
        format!(
            "{}://{authority}/",
            if scheme == "https" { "wss" } else { "ws" }
        )
    }

    /// Host name (as written, never resolved here) and port.
    pub fn host_port(&self) -> (String, u16) {
        let (scheme, authority) = self.split();
        let default = if scheme == "https" { 443 } else { 80 };
        match authority.rsplit_once(':') {
            Some((host, port)) => (host.to_owned(), port.parse().unwrap_or(default)),
            None => (authority.to_owned(), default),
        }
    }

    /// Whether `profile` may be used to reach this server: an onion service only through Tor.
    pub fn allows(&self, profile: &NetworkProfile) -> bool {
        !self.is_onion() || profile.is_tor()
    }

    fn split(&self) -> (&str, &str) {
        self.origin
            .split_once("://")
            .unwrap_or(("https", &self.origin))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn urls_and_ports() {
        let e = ServerEndpoint::new("https://darkp2p.com").unwrap();
        assert_eq!(e.web_socket_url(), "wss://darkp2p.com/");
        assert_eq!(e.host_port(), ("darkp2p.com".to_owned(), 443));
        let e = ServerEndpoint::new("http://127.0.0.1:8080").unwrap();
        assert_eq!(e.web_socket_url(), "ws://127.0.0.1:8080/");
        assert_eq!(e.host_port(), ("127.0.0.1".to_owned(), 8080));
        assert!(!e.is_tls());
        assert!(ServerEndpoint::new("https://DarkP2P.com").is_none());
        assert!(ServerEndpoint::new("https://darkp2p.com/").is_none());
    }

    #[test]
    fn onion_only_through_tor() {
        let onion = ServerEndpoint::new(
            "http://abcdefghijklmnopqrstuvwxyz234567abcdefghijklmnopqrstuvwx.onion",
        )
        .unwrap();
        let tor = NetworkProfile::Tor {
            socks: "127.0.0.1:9050".parse().unwrap(),
            isolation: None,
        };
        assert!(!onion.allows(&NetworkProfile::Clearnet));
        assert!(onion.allows(&tor));
        let clear = ServerEndpoint::new("https://darkp2p.com").unwrap();
        assert!(clear.allows(&NetworkProfile::Clearnet) && clear.allows(&tor));
        assert_eq!(format!("{tor:?}"), "Tor(9050)");
    }
}
