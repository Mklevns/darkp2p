//! The signaling server's JSON text messages, both ways.
//!
//! Descriptions (`Debug`) never show a room ID, token, SDP, candidate line or
//! TURN credential: those carry addresses and secrets.

use crate::json::{self, JsonValue};

/// One entry of the server's `iceServers`.
#[derive(Clone, PartialEq, Eq)]
pub struct IceServer {
    pub urls: Vec<String>,
    pub username: Option<String>,
    pub credential: Option<String>,
}

impl IceServer {
    pub fn new(urls: &[&str]) -> Self {
        Self {
            urls: urls.iter().map(|u| (*u).to_owned()).collect(),
            username: None,
            credential: None,
        }
    }
}

impl std::fmt::Debug for IceServer {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "IceServer({} urls)", self.urls.len())
    }
}

/// A message this client sends to the signaling server.
#[derive(Clone, PartialEq, Eq)]
pub enum ClientMessage {
    /// `token` is the Pro token, or empty. Only the room ID goes to the server, never the key.
    Join {
        room: String,
        token: String,
    },
    Offer {
        sdp: String,
    },
    Answer {
        sdp: String,
    },
    Candidate {
        candidate: String,
        sdp_mid: Option<String>,
        sdp_mline_index: Option<u16>,
    },
    WsFallback,
}

impl ClientMessage {
    pub fn to_json(&self) -> String {
        let value = match self {
            ClientMessage::Join { room, token } => json::obj([
                ("type", Some(json::str("join"))),
                ("room", Some(json::str(room.as_str()))),
                ("token", Some(json::str(token.as_str()))),
            ]),
            ClientMessage::Offer { sdp } => json::obj([
                ("type", Some(json::str("offer"))),
                (
                    "offer",
                    Some(json::obj([
                        ("type", Some(json::str("offer"))),
                        ("sdp", Some(json::str(sdp.as_str()))),
                    ])),
                ),
            ]),
            ClientMessage::Answer { sdp } => json::obj([
                ("type", Some(json::str("answer"))),
                (
                    "answer",
                    Some(json::obj([
                        ("type", Some(json::str("answer"))),
                        ("sdp", Some(json::str(sdp.as_str()))),
                    ])),
                ),
            ]),
            ClientMessage::Candidate {
                candidate,
                sdp_mid,
                sdp_mline_index,
            } => json::obj([
                ("type", Some(json::str("candidate"))),
                (
                    "candidate",
                    Some(json::obj([
                        ("candidate", Some(json::str(candidate.as_str()))),
                        (
                            "sdpMid",
                            Some(sdp_mid.as_deref().map_or(JsonValue::Null, json::str)),
                        ),
                        (
                            "sdpMLineIndex",
                            Some(
                                sdp_mline_index
                                    .map_or(JsonValue::Null, |i| json::num(i64::from(i))),
                            ),
                        ),
                        ("usernameFragment", Some(JsonValue::Null)),
                    ])),
                ),
            ]),
            ClientMessage::WsFallback => json::obj([("type", Some(json::str("ws-fallback")))]),
        };
        json::stringify(&value)
    }
}

impl std::fmt::Debug for ClientMessage {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            ClientMessage::Join { .. } => "Join(***)",
            ClientMessage::Offer { .. } => "Offer(***)",
            ClientMessage::Answer { .. } => "Answer(***)",
            ClientMessage::Candidate { .. } => "Candidate(***)",
            ClientMessage::WsFallback => "WsFallback",
        })
    }
}

pub const RELAY_LIMIT_EXCEEDED: &str = "relay-limit-exceeded";
pub const RELAY_BUSY: &str = "relay-busy";
pub const RELAY_IDLE: &str = "relay-idle";
pub const INVALID_ROOM: &str = "invalid-room";

/// A message from the signaling server: its own, or the peer's forwarded by it.
#[derive(Clone, PartialEq, Eq)]
pub enum ServerMessage {
    /// Both peers are in the room. The relay figures are None from a server too old to send them.
    Ready {
        initiator: bool,
        ice_servers: Vec<IceServer>,
        turn_enabled: bool,
        ws_relay_cap: Option<i64>,
        ws_relay_remaining: Option<i64>,
    },
    Full,
    PeerLeft,
    Error {
        reason: Option<String>,
    },
    Offer {
        sdp: String,
    },
    Answer {
        sdp: String,
    },
    Candidate {
        candidate: String,
        sdp_mid: Option<String>,
        sdp_mline_index: Option<u16>,
    },
    WsFallback,
}

/// The `error` reasons server.js sends.
const SERVER_ERRORS: [&str; 5] = [
    "relay-limit-exceeded",
    "invalid-room",
    "relay-busy",
    "relay-stalled",
    "relay-idle",
];

impl std::fmt::Debug for ServerMessage {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            ServerMessage::Ready {
                initiator,
                turn_enabled,
                ..
            } => {
                write!(
                    f,
                    "Ready {{ initiator: {initiator}, turn_enabled: {turn_enabled}, .. }}"
                )
            }
            ServerMessage::Full => f.write_str("Full"),
            ServerMessage::PeerLeft => f.write_str("PeerLeft"),
            // The server's own reasons by name; anything else is not shown.
            ServerMessage::Error { reason } => {
                let reason = match reason.as_deref() {
                    None => "none",
                    Some(r) => SERVER_ERRORS
                        .iter()
                        .copied()
                        .find(|k| *k == r)
                        .unwrap_or("other"),
                };
                write!(f, "Error({reason})")
            }
            ServerMessage::Offer { .. } => f.write_str("Offer(***)"),
            ServerMessage::Answer { .. } => f.write_str("Answer(***)"),
            ServerMessage::Candidate { .. } => f.write_str("Candidate(***)"),
            ServerMessage::WsFallback => f.write_str("WsFallback"),
        }
    }
}

impl ServerMessage {
    /// None for anything the web client would ignore.
    pub fn parse(text: &str) -> Option<ServerMessage> {
        let JsonValue::Obj(msg) = json::parse(text).ok()? else {
            return None;
        };
        let text_of =
            |o: &json::JsonObject, k: &str| o.get(k).and_then(JsonValue::as_str).map(str::to_owned);
        let sdp_of = |k: &str| {
            msg.get(k)
                .and_then(JsonValue::as_obj)
                .and_then(|o| text_of(o, "sdp"))
        };
        let truthy = |k: &str| msg.get(k).is_some_and(JsonValue::truthy);
        Some(match msg.get("type").and_then(JsonValue::as_str)? {
            "ready" => ServerMessage::Ready {
                initiator: truthy("initiator"),
                ice_servers: msg
                    .get("iceServers")
                    .and_then(JsonValue::as_arr)
                    .map(|items| items.iter().filter_map(ice_server).collect())
                    .unwrap_or_default(),
                // relayEnabled is the older name of turnEnabled; the page reads it.
                turn_enabled: truthy("relayEnabled") || truthy("turnEnabled"),
                ws_relay_cap: msg.get("wsRelayCap").and_then(JsonValue::as_safe_integer),
                ws_relay_remaining: msg
                    .get("wsRelayRemaining")
                    .and_then(JsonValue::as_safe_integer),
            },
            "full" => ServerMessage::Full,
            "peer-left" => ServerMessage::PeerLeft,
            "error" => ServerMessage::Error {
                reason: text_of(&msg, "reason"),
            },
            "offer" => ServerMessage::Offer {
                sdp: sdp_of("offer")?,
            },
            "answer" => ServerMessage::Answer {
                sdp: sdp_of("answer")?,
            },
            "candidate" => {
                let c = msg.get("candidate").and_then(JsonValue::as_obj)?;
                ServerMessage::Candidate {
                    candidate: text_of(c, "candidate")?,
                    sdp_mid: text_of(c, "sdpMid"),
                    sdp_mline_index: c
                        .get("sdpMLineIndex")
                        .and_then(JsonValue::as_safe_integer)
                        .and_then(|i| u16::try_from(i).ok()),
                }
            }
            "ws-fallback" => ServerMessage::WsFallback,
            _ => return None,
        })
    }
}

fn ice_server(v: &JsonValue) -> Option<IceServer> {
    let o = v.as_obj()?;
    let urls: Vec<String> = match o.get("urls") {
        Some(JsonValue::Str(u)) => vec![u.clone()],
        Some(JsonValue::Arr(items)) => items
            .iter()
            .filter_map(JsonValue::as_str)
            .map(str::to_owned)
            .collect(),
        _ => Vec::new(),
    };
    if urls.is_empty() {
        return None;
    }
    let text = |k: &str| o.get(k).and_then(JsonValue::as_str).map(str::to_owned);
    Some(IceServer {
        urls,
        username: text("username"),
        credential: text("credential"),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn messages_parse_as_the_page_reads_them() {
        let ready = ServerMessage::parse(
            r#"{"type":"ready","initiator":true,"iceServers":[{"urls":"stun:a"},{"urls":["turn:b","turn:c"],"username":"u","credential":"p"},7],"turnEnabled":true,"relayEnabled":true,"wsRelayCap":524288000,"wsRelayRemaining":1,"extra":1}"#,
        );
        assert_eq!(
            ready,
            Some(ServerMessage::Ready {
                initiator: true,
                ice_servers: vec![
                    IceServer::new(&["stun:a"]),
                    IceServer {
                        urls: vec!["turn:b".into(), "turn:c".into()],
                        username: Some("u".into()),
                        credential: Some("p".into())
                    },
                ],
                turn_enabled: true,
                ws_relay_cap: Some(524_288_000),
                ws_relay_remaining: Some(1),
            })
        );
        assert_eq!(
            ServerMessage::parse(r#"{"type":"ready"}"#),
            Some(ServerMessage::Ready {
                initiator: false,
                ice_servers: vec![],
                turn_enabled: false,
                ws_relay_cap: None,
                ws_relay_remaining: None
            })
        );
        assert_eq!(
            ServerMessage::parse(r#"{"type":"error","reason":"relay-busy"}"#),
            Some(ServerMessage::Error {
                reason: Some("relay-busy".into())
            })
        );
        assert_eq!(
            ServerMessage::parse(
                r#"{"type":"candidate","candidate":{"candidate":"c","sdpMid":null,"sdpMLineIndex":null,"usernameFragment":null}}"#
            ),
            Some(ServerMessage::Candidate {
                candidate: "c".into(),
                sdp_mid: None,
                sdp_mline_index: None
            })
        );
        for bad in [
            "",
            "null",
            "[]",
            "7",
            "{",
            r#"{"type":"offer"}"#,
            r#"{"type":"offer","offer":{"sdp":7}}"#,
            r#"{"type":"nope"}"#,
            r#"{"type":7}"#,
        ] {
            assert_eq!(ServerMessage::parse(bad), None, "{bad}");
        }
    }

    #[test]
    fn messages_serialize_as_the_page_writes_them() {
        assert_eq!(
            ClientMessage::Join {
                room: "abc".into(),
                token: String::new()
            }
            .to_json(),
            r#"{"type":"join","room":"abc","token":""}"#
        );
        assert_eq!(
            ClientMessage::Offer {
                sdp: "v=0\r\n".into()
            }
            .to_json(),
            r#"{"type":"offer","offer":{"type":"offer","sdp":"v=0\r\n"}}"#
        );
        assert_eq!(
            ClientMessage::Candidate {
                candidate: "c".into(),
                sdp_mid: Some("0".into()),
                sdp_mline_index: Some(0)
            }
            .to_json(),
            r#"{"type":"candidate","candidate":{"candidate":"c","sdpMid":"0","sdpMLineIndex":0,"usernameFragment":null}}"#
        );
        assert_eq!(
            ClientMessage::WsFallback.to_json(),
            r#"{"type":"ws-fallback"}"#
        );
    }

    #[test]
    fn descriptions_hide_secrets_and_addresses() {
        let join = ClientMessage::Join {
            room: "a1b2c3d4e5f60718".into(),
            token: "secret".into(),
        };
        let candidate = ServerMessage::Candidate {
            candidate: "candidate:1 1 udp 1 192.168.1.2 5 typ host".into(),
            sdp_mid: None,
            sdp_mline_index: None,
        };
        let ice = IceServer {
            urls: vec!["turn:t".into()],
            username: Some("user".into()),
            credential: Some("pass".into()),
        };
        let all = format!("{join:?} {candidate:?} {ice:?}");
        for hidden in ["secret", "a1b2c3d4", "192.168", "user", "pass", "turn:t"] {
            assert!(!all.contains(hidden), "{hidden} in {all}");
        }
    }

    #[test]
    fn error_reasons_are_named_only_when_known() {
        let known = ServerMessage::Error {
            reason: Some("relay-busy".into()),
        };
        let other = ServerMessage::Error {
            reason: Some("secret".into()),
        };
        assert_eq!(format!("{known:?}"), "Error(relay-busy)");
        assert_eq!(format!("{other:?}"), "Error(other)");
    }
}
