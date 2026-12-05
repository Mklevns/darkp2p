//! Room links: `<origin>/#<roomId>:<key>`. Everything after `#` stays on the
//! two devices: only the room ID is ever sent to the server.

use crate::bytes;
use crate::constants::ROOM_KEY_LEN;
use crate::frame::RoomKey;

/// A room: the server it lives on, its ID and its key.
#[derive(Clone)]
pub struct RoomLink {
    /// `https://host[:port]` or `http://<name>.onion`: selects the server and the Origin header.
    pub origin: String,
    pub room_id: String,
    pub key: RoomKey,
}

impl std::fmt::Debug for RoomLink {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        // The room ID, even a prefix of it, names the room on the server.
        f.write_str("RoomLink(***)")
    }
}

impl RoomLink {
    /// A new room on `origin` from 16 random bytes of ID and 32 of key.
    pub fn generate(origin: &str, id: [u8; 16], key: [u8; ROOM_KEY_LEN]) -> Option<RoomLink> {
        Some(RoomLink {
            origin: normalize_origin(origin)?,
            room_id: bytes::to_hex(&id),
            key: RoomKey::new(key),
        })
    }

    pub fn fragment(&self) -> String {
        format!("{}:{}", self.room_id, self.key.to_base64url())
    }

    /// Built from the parts, never from a received URL, so a query string (a
    /// payment return) never ends up in it.
    pub fn share_url(&self) -> String {
        format!("{}/#{}", self.origin, self.fragment())
    }

    pub fn is_onion(&self) -> bool {
        is_onion_origin(&self.origin)
    }

    /// A full share link. None unless it is http(s) with a host and a valid fragment.
    pub fn parse(url: &str) -> Option<RoomLink> {
        let (base, fragment) = url.split_once('#')?;
        let origin = normalize_origin(base)?;
        let (room_id, key) = parse_fragment(fragment)?;
        Some(RoomLink {
            origin,
            room_id,
            key,
        })
    }
}

fn is_room_id(s: &str) -> bool {
    (16..=64).contains(&s.len()) && s.bytes().all(|b| b.is_ascii_hexdigit())
}

/// The room ID and key in the text after `#`, by the web client's
/// `parseRoomFragment`: exactly two `:`-separated parts, 16 to 64 hex digits,
/// and at least 43 characters of Base64 that decode to exactly 32 bytes.
pub fn parse_fragment(fragment: &str) -> Option<(String, RoomKey)> {
    let mut parts = fragment.split(':');
    let (id, key, rest) = (parts.next()?, parts.next()?, parts.next());
    // JavaScript counts the key's length in UTF-16 units.
    if rest.is_some() || !is_room_id(id) || key.encode_utf16().count() < 43 {
        return None;
    }
    let raw = zeroize::Zeroizing::new(bytes::base64url_decode(key)?);
    Some((id.to_owned(), RoomKey::from_slice(&raw)?))
}

/// `scheme://host[:port]` of an http(s) URL, lower-cased, the default port
/// dropped. None for anything else, including user info, IP literals other than
/// 127.0.0.1, and cleartext http to a host that is neither `.onion` nor loopback.
/// A path, query or fragment after the authority is ignored.
pub fn normalize_origin(url: &str) -> Option<String> {
    let url = url.trim();
    let (scheme, rest) = url.split_once("://")?;
    let scheme = scheme.to_ascii_lowercase();
    if scheme != "http" && scheme != "https" {
        return None;
    }
    let authority = &rest[..rest.find(['/', '?', '#']).unwrap_or(rest.len())];
    if authority.contains('@') {
        return None;
    }
    let (host, port) = match authority.rsplit_once(':') {
        Some((h, p)) => (h, Some(p)),
        None => (authority, None),
    };
    let host = host.to_ascii_lowercase();
    let valid_host = !host.is_empty()
        && host
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'.' || b == b'-')
        && !host.starts_with(['.', '-'])
        && !host.ends_with(['.', '-']);
    if !valid_host {
        return None;
    }
    let default_port: u16 = if scheme == "https" { 443 } else { 80 };
    let port = match port {
        None | Some("") => None,
        Some(p) if p.bytes().all(|b| b.is_ascii_digit()) && p.len() <= 5 => {
            Some(p.parse::<u32>().ok().filter(|n| *n <= 65535)? as u16)
        }
        Some(_) => return None,
    };
    // Cleartext only where TLS adds nothing: onion services and this device itself.
    let cleartext_ok = host.ends_with(".onion") || host == "localhost" || host == "127.0.0.1";
    if scheme != "https" && !cleartext_ok {
        return None;
    }
    Some(match port {
        Some(p) if p != default_port => format!("{scheme}://{host}:{p}"),
        _ => format!("{scheme}://{host}"),
    })
}

pub fn is_onion_origin(origin: &str) -> bool {
    let host = origin.split_once("://").map_or(origin, |(_, rest)| rest);
    host.split(':').next().unwrap_or("").ends_with(".onion")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn origins() {
        assert_eq!(
            normalize_origin("https://DarkP2P.com").as_deref(),
            Some("https://darkp2p.com")
        );
        assert_eq!(
            normalize_origin(" https://darkp2p.com:443/x?y#z ").as_deref(),
            Some("https://darkp2p.com")
        );
        assert_eq!(
            normalize_origin("https://darkp2p.com:8443").as_deref(),
            Some("https://darkp2p.com:8443")
        );
        assert_eq!(
            normalize_origin("http://abc.onion").as_deref(),
            Some("http://abc.onion")
        );
        assert_eq!(
            normalize_origin("http://localhost:3000").as_deref(),
            Some("http://localhost:3000")
        );
        assert_eq!(
            normalize_origin("http://127.0.0.1:80").as_deref(),
            Some("http://127.0.0.1")
        );
        for bad in [
            "http://darkp2p.com",
            "ftp://darkp2p.com",
            "https://user@darkp2p.com",
            "https://",
            "https://dark_p2p.com",
            "https://[::1]",
            "https://darkp2p.com:99999",
            "https://darkp2p.com:x",
            "darkp2p.com",
            "https://.darkp2p.com",
        ] {
            assert_eq!(normalize_origin(bad), None, "{bad}");
        }
    }

    #[test]
    fn links() {
        let link = RoomLink::parse("https://darkp2p.com/#a1b2c3d4e5f60718293a4b5c6d7e8f90:1NjQbyYW4xtHvOii5vbL6BmZsrfgYama8DAbN7tqJTI").unwrap();
        assert_eq!(link.origin, "https://darkp2p.com");
        assert_eq!(
            link.share_url(),
            "https://darkp2p.com/#a1b2c3d4e5f60718293a4b5c6d7e8f90:1NjQbyYW4xtHvOii5vbL6BmZsrfgYama8DAbN7tqJTI"
        );
        assert!(!link.is_onion());
        assert!(RoomLink::parse("https://darkp2p.com/").is_none());
        let made = RoomLink::generate("http://x.onion", [7; 16], [9; 32]).unwrap();
        assert!(made.is_onion());
        assert_eq!(
            RoomLink::parse(&made.share_url()).unwrap().fragment(),
            made.fragment()
        );
        assert_eq!(format!("{made:?}"), "RoomLink(***)");
    }
}
