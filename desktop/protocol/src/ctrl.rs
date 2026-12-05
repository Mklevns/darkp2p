//! Control messages: what the receiver reads, and the exact JSON each sender writes.

use crate::bytes;
use crate::constants::*;
use crate::json::{self, JsonObject, JsonValue};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum AbortReason {
    User,
    Integrity,
    Disk,
    Timeout,
}

impl AbortReason {
    pub const ALL: [AbortReason; 4] = [
        AbortReason::User,
        AbortReason::Integrity,
        AbortReason::Disk,
        AbortReason::Timeout,
    ];

    pub fn wire(self) -> &'static str {
        match self {
            AbortReason::User => "user",
            AbortReason::Integrity => "integrity",
            AbortReason::Disk => "disk",
            AbortReason::Timeout => "timeout",
        }
    }

    pub fn from_wire(wire: Option<&str>) -> Option<Self> {
        Self::ALL.into_iter().find(|r| Some(r.wire()) == wire)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum DeclineReason {
    User,
    Size,
    Busy,
}

impl DeclineReason {
    pub const ALL: [DeclineReason; 3] = [
        DeclineReason::User,
        DeclineReason::Size,
        DeclineReason::Busy,
    ];

    pub fn wire(self) -> &'static str {
        match self {
            DeclineReason::User => "user",
            DeclineReason::Size => "size",
            DeclineReason::Busy => "busy",
        }
    }

    pub fn from_wire(wire: Option<&str>) -> Option<Self> {
        Self::ALL.into_iter().find(|r| Some(r.wire()) == wire)
    }
}

/// A violation of the transfer protocol. `reason` is the abort reason to send to the peer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProtocolError {
    pub reason: AbortReason,
    pub message: String,
}

impl ProtocolError {
    pub fn integrity(message: impl Into<String>) -> Self {
        Self {
            reason: AbortReason::Integrity,
            message: message.into(),
        }
    }
}

impl std::fmt::Display for ProtocolError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{} ({})", self.message, self.reason.wire())
    }
}

impl std::error::Error for ProtocolError {}

/// File metadata after validation ([`parse_meta`]).
#[derive(Clone, PartialEq, Eq)]
pub struct ValidMeta {
    pub name: String,
    pub size: u64,
    pub mime: String,
    pub chunks: u64,
}

// Never the file name or type.
impl std::fmt::Debug for ValidMeta {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "ValidMeta {{ size: {}, chunks: {}, .. }}",
            self.size, self.chunks
        )
    }
}

/// A peer-supplied reason for `Debug`: a known wire word, or a marker.
fn known_reason(reason: Option<&str>, known: &[&'static str]) -> &'static str {
    match reason {
        None => "none",
        Some(r) => known.iter().copied().find(|k| *k == r).unwrap_or("other"),
    }
}

/// Optional features a client offers in its `hello` (`"caps": [...]`). A
/// feature is used only when both peers offer it; a peer ignores names it does
/// not know.
pub mod capabilities {
    /// Text chat (Android and desktop; the page offers it too).
    pub const CHAT: &str = "chat";
    /// The safety number.
    pub const SAS: &str = "sas";
    /// Names read from one hello; more are ignored.
    pub const MAX_LISTED: usize = 16;
}

/// Chat streams: one random transfer ID per side and session, CTRL frames
/// numbered 0, 1, 2, ...
pub mod chat {
    /// Longest message, in UTF-8 bytes.
    pub const MAX_TEXT_BYTES: usize = 8 * 1024;
    /// Messages awaiting their receipt.
    pub const WINDOW: usize = 8;
    /// Relay budget a message must leave untouched.
    pub const RELAY_RESERVE: u64 = super::RELAY_MIN_REMAINING;
}

pub const DEFAULT_NAME: &str = "download.bin";
pub const DEFAULT_MIME: &str = "application/octet-stream";

/// A control message as the receiver understands it. The web client inspects
/// the parsed JSON field by field; the decoding here makes the same decisions,
/// so anything it would refuse arrives as a value the state machines refuse too.
#[derive(Clone, PartialEq)]
pub enum Ctrl {
    /// `nonce` and `sas_commit` are None unless text. `caps` lists the names
    /// offered (strings only, at most [`capabilities::MAX_LISTED`] read).
    Hello {
        version_ok: bool,
        nonce: Option<String>,
        caps: Vec<String>,
        sas_commit: Option<String>,
    },
    HelloAck {
        sas_nonce: Option<String>,
    },
    /// Not yet validated: see [`parse_meta`].
    Meta(JsonObject),
    /// A field is None unless it is a safe integer.
    Done {
        chunks: Option<i64>,
        size: Option<i64>,
    },
    Accept,
    Decline {
        reason: Option<String>,
    },
    /// `valid` is false for a `seq` that is not a safe integer, or a `done`
    /// that is present but not `true`.
    Ack {
        seq: i64,
        done: bool,
        valid: bool,
    },
    Complete,
    Abort {
        reason: Option<String>,
    },
    Chat {
        text: Option<String>,
    },
    ChatAck {
        seq: Option<i64>,
    },
    /// Any other JSON object, or an array.
    Unknown,
}

impl std::fmt::Debug for Ctrl {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Ctrl::Hello {
                version_ok, caps, ..
            } => {
                // Peer-supplied names: only the count.
                write!(
                    f,
                    "Hello {{ version_ok: {version_ok}, caps: {}, .. }}",
                    caps.len()
                )
            }
            Ctrl::HelloAck { sas_nonce } => {
                write!(f, "HelloAck {{ sas_nonce: {} }}", sas_nonce.is_some())
            }
            Ctrl::Meta(_) => f.write_str("Meta(***)"),
            Ctrl::Done { chunks, size } => {
                write!(f, "Done {{ chunks: {chunks:?}, size: {size:?} }}")
            }
            Ctrl::Accept => f.write_str("Accept"),
            Ctrl::Decline { reason } => {
                let known = DeclineReason::ALL.map(DeclineReason::wire);
                let reason = known_reason(reason.as_deref(), &known);
                write!(f, "Decline {{ reason: {reason} }}")
            }
            Ctrl::Ack { seq, done, valid } => {
                write!(f, "Ack {{ seq: {seq}, done: {done}, valid: {valid} }}")
            }
            Ctrl::Complete => f.write_str("Complete"),
            Ctrl::Abort { reason } => {
                let known = AbortReason::ALL.map(AbortReason::wire);
                let reason = known_reason(reason.as_deref(), &known);
                write!(f, "Abort {{ reason: {reason} }}")
            }
            // Never log chat text.
            Ctrl::Chat { .. } => f.write_str("Chat(***)"),
            Ctrl::ChatAck { seq } => write!(f, "ChatAck {{ seq: {seq:?} }}"),
            Ctrl::Unknown => f.write_str("Unknown"),
        }
    }
}

impl Ctrl {
    /// Fails (integrity) when the payload is not a JSON object or array.
    pub fn decode(payload: &[u8]) -> Result<Ctrl, ProtocolError> {
        match json::parse_utf8(payload) {
            Ok(JsonValue::Obj(o)) => Ok(Ctrl::of(&o)),
            // typeof [] === 'object': the page lets it through, then finds no type.
            Ok(JsonValue::Arr(_)) => Ok(Ctrl::Unknown),
            _ => Err(ProtocolError::integrity("Malformed control frame")),
        }
    }

    pub fn of(o: &JsonObject) -> Ctrl {
        let text = |key: &str| o.get(key).and_then(JsonValue::as_str).map(str::to_owned);
        let int = |key: &str| o.get(key).and_then(JsonValue::as_safe_integer);
        match o.get("type").and_then(JsonValue::as_str) {
            Some("hello") => Ctrl::Hello {
                version_ok: o.get("v").and_then(JsonValue::as_f64)
                    == Some(f64::from(PROTOCOL_VERSION)),
                nonce: text("nonce"),
                // Anything but a list of strings offers nothing; unknown names are kept and ignored.
                caps: o
                    .get("caps")
                    .and_then(JsonValue::as_arr)
                    .map(|items| {
                        let mut caps: Vec<String> = Vec::new();
                        for name in items
                            .iter()
                            .take(capabilities::MAX_LISTED)
                            .filter_map(JsonValue::as_str)
                        {
                            if !caps.iter().any(|c| c == name) {
                                caps.push(name.to_owned());
                            }
                        }
                        caps
                    })
                    .unwrap_or_default(),
                sas_commit: text("sasCommit"),
            },
            Some("chat") => Ctrl::Chat { text: text("text") },
            Some("chat-ack") => Ctrl::ChatAck { seq: int("seq") },
            Some("hello-ack") => Ctrl::HelloAck {
                sas_nonce: text("sasNonce"),
            },
            Some("meta") => Ctrl::Meta(o.clone()),
            Some("done") => Ctrl::Done {
                chunks: int("chunks"),
                size: int("size"),
            },
            Some("accept") => Ctrl::Accept,
            Some("decline") => Ctrl::Decline {
                reason: text("reason"),
            },
            Some("ack") => {
                let seq = int("seq");
                let done = o.get("done");
                let done_true = done == Some(&JsonValue::Bool(true));
                Ctrl::Ack {
                    seq: seq.unwrap_or(-1),
                    done: done_true,
                    valid: seq.is_some() && (done.is_none() || done_true),
                }
            }
            Some("complete") => Ctrl::Complete,
            Some("abort") => Ctrl::Abort {
                reason: text("reason"),
            },
            _ => Ctrl::Unknown,
        }
    }
}

/// Validates a decoded meta object, as the page's `RxStateMachine.parseMeta`.
pub fn parse_meta(raw: &JsonObject) -> Result<ValidMeta, ProtocolError> {
    let size = raw
        .get("size")
        .and_then(JsonValue::as_safe_integer)
        .filter(|s| *s >= 0);
    let Some(size) = size else {
        return Err(ProtocolError::integrity("Invalid file size in metadata"));
    };
    let chunks = raw.get("chunks").and_then(JsonValue::as_safe_integer);
    let valid = |c: i64| {
        c >= 0
            && c as u64 <= MAX_FILE_CHUNKS
            && if size == 0 {
                c == 0
            } else {
                c >= 1 && c <= size
            }
    };
    let Some(chunks) = chunks.filter(|c| valid(*c)) else {
        return Err(ProtocolError::integrity("Invalid chunk count in metadata"));
    };
    // The page's `String(meta.name || 'download.bin')` with separators replaced.
    let name = match raw.get("name") {
        Some(v) if v.truthy() => v.js_string(),
        _ => DEFAULT_NAME.to_owned(),
    }
    .replace(['\\', '/'], "_");
    let mime = raw
        .get("mime")
        .and_then(JsonValue::as_str)
        .filter(|m| !m.is_empty())
        .unwrap_or(DEFAULT_MIME)
        .to_owned();
    Ok(ValidMeta {
        name,
        size: size as u64,
        mime,
        chunks: chunks as u64,
    })
}

// ---- Encoding: the exact JSON text the web client produces for each message. ----

/// Fields in the page's order: `type`, `v`, `nonce`, then `caps` when not empty
/// and `sasCommit` when given.
pub fn hello(nonce: &[u8], caps: &[&str], sas_commit: Option<&[u8]>) -> String {
    json::stringify(&json::obj([
        ("type", Some(json::str("hello"))),
        ("v", Some(json::num(i64::from(PROTOCOL_VERSION)))),
        ("nonce", Some(json::str(bytes::base64url_encode(nonce)))),
        (
            "caps",
            (!caps.is_empty())
                .then(|| JsonValue::Arr(caps.iter().map(|c| json::str(*c)).collect())),
        ),
        (
            "sasCommit",
            sas_commit.map(|c| json::str(bytes::base64url_encode(c))),
        ),
    ]))
}

pub fn hello_ack(sas_nonce: Option<&[u8]>) -> String {
    json::stringify(&json::obj([
        ("type", Some(json::str("hello-ack"))),
        ("v", Some(json::num(i64::from(PROTOCOL_VERSION)))),
        (
            "sasNonce",
            sas_nonce.map(|n| json::str(bytes::base64url_encode(n))),
        ),
    ]))
}

pub fn chat(text: &str) -> String {
    json::stringify(&json::obj([
        ("type", Some(json::str("chat"))),
        ("text", Some(json::str(text))),
    ]))
}

pub fn chat_ack(seq: u64) -> String {
    format!(r#"{{"type":"chat-ack","seq":{seq}}}"#)
}

pub fn meta(name: &str, size: u64, mime: &str, chunks: u64) -> String {
    json::stringify(&json::obj([
        ("type", Some(json::str("meta"))),
        ("name", Some(json::str(name))),
        ("size", Some(JsonValue::Num(size as f64))),
        ("mime", Some(json::str(mime))),
        ("chunks", Some(JsonValue::Num(chunks as f64))),
    ]))
}

pub fn done(chunks: u64, size: u64) -> String {
    format!(r#"{{"type":"done","chunks":{chunks},"size":{size}}}"#)
}

pub fn accept() -> String {
    r#"{"type":"accept"}"#.to_owned()
}

pub fn decline(reason: DeclineReason) -> String {
    format!(r#"{{"type":"decline","reason":"{}"}}"#, reason.wire())
}

/// A final ack carries `"done":true`; any other ack has no `done` field at all.
pub fn ack(seq: u64, last: bool) -> String {
    if last {
        format!(r#"{{"type":"ack","seq":{seq},"done":true}}"#)
    } else {
        format!(r#"{{"type":"ack","seq":{seq}}}"#)
    }
}

pub fn complete() -> String {
    r#"{"type":"complete"}"#.to_owned()
}

pub fn abort(reason: AbortReason) -> String {
    format!(r#"{{"type":"abort","reason":"{}"}}"#, reason.wire())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn decode(s: &str) -> Ctrl {
        Ctrl::decode(s.as_bytes()).unwrap()
    }

    #[test]
    fn decoding_follows_the_page() {
        assert!(Ctrl::decode(b"42").is_err());
        assert!(Ctrl::decode(b"{").is_err());
        assert_eq!(decode("[1]"), Ctrl::Unknown);
        assert_eq!(decode(r#"{"type":"nope"}"#), Ctrl::Unknown);
        assert_eq!(
            decode(r#"{"type":"ack","seq":3}"#),
            Ctrl::Ack {
                seq: 3,
                done: false,
                valid: true
            }
        );
        assert_eq!(
            decode(r#"{"type":"ack","seq":3,"done":false}"#),
            Ctrl::Ack {
                seq: 3,
                done: false,
                valid: false
            }
        );
        assert_eq!(
            decode(r#"{"type":"ack","seq":3.0,"done":true}"#),
            Ctrl::Ack {
                seq: 3,
                done: true,
                valid: true
            }
        );
        assert_eq!(
            decode(r#"{"type":"ack","seq":"3"}"#),
            Ctrl::Ack {
                seq: -1,
                done: false,
                valid: false
            }
        );
        let Ctrl::Hello {
            version_ok, caps, ..
        } = decode(r#"{"type":"hello","v":3.0,"nonce":"x","caps":["sas",1,"chat","sas"]}"#)
        else {
            panic!()
        };
        assert!(version_ok);
        assert_eq!(caps, vec!["sas", "chat"]);
        let Ctrl::Hello { caps, .. } = decode(r#"{"type":"hello","v":3,"caps":"sas"}"#) else {
            panic!()
        };
        assert!(caps.is_empty());
    }

    #[test]
    fn encoders_match_the_page() {
        assert_eq!(ack(64, false), r#"{"type":"ack","seq":64}"#);
        assert_eq!(ack(3, true), r#"{"type":"ack","seq":3,"done":true}"#);
        assert_eq!(hello_ack(None), r#"{"type":"hello-ack","v":3}"#);
        assert_eq!(chat_ack(7), r#"{"type":"chat-ack","seq":7}"#);
        assert_eq!(
            hello(&[0u8; 3], &["chat", "sas"], None),
            r#"{"type":"hello","v":3,"nonce":"AAAA","caps":["chat","sas"]}"#
        );
    }

    #[test]
    fn debug_hides_peer_text() {
        let meta = parse_meta(
            &match crate::json::parse(&meta("secret.pdf", 10, "x/secret", 1)) {
                Ok(crate::json::JsonValue::Obj(o)) => o,
                _ => unreachable!(),
            },
        )
        .unwrap();
        let hello = decode(r#"{"type":"hello","v":3,"caps":["chat","secret"]}"#);
        let abort = decode(r#"{"type":"abort","reason":"secret"}"#);
        let decline = decode(r#"{"type":"decline","reason":"size"}"#);
        let all = format!("{meta:?} {hello:?} {abort:?} {decline:?}");
        assert!(!all.contains("secret"), "{all}");
        assert!(all.contains("caps: 2"), "{all}");
        assert!(all.contains("Abort { reason: other }"), "{all}");
        assert!(all.contains("Decline { reason: size }"), "{all}");
    }
}
