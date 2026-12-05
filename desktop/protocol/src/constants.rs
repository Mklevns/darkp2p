//! Constants of the `darkp2p/v3` wire format and its timing rules.
//!
//! Each value mirrors the constant of the same name in the web client
//! (`public/index.html`) and in Android's `WireConstants`. The `constants` test
//! compares them with the ones exported into `test/vectors/v3.json`.

// Frame layout: type(1) | transferId(16) | seq(4, BE) | iv(12) | ciphertext || tag(16).
pub const FRAME_TYPE_HELLO: u8 = 0x20;
pub const FRAME_TYPE_CTRL: u8 = 0x21;
pub const FRAME_TYPE_DATA: u8 = 0x22;

/// Frame types of wire formats v1 and v2: a peer sending one is outdated.
pub const LEGACY_FRAME_TYPES: [u8; 4] = [0x01, 0x02, 0x11, 0x12];

pub const ROLE_INITIATOR: u8 = 0x01;
pub const ROLE_RESPONDER: u8 = 0x02;

pub const ROOM_KEY_LEN: usize = 32;
pub const SESSION_NONCE_LEN: usize = 32;
pub const TRANSFER_ID_LEN: usize = 16;
pub const FRAME_IV_LEN: usize = 12;
pub const FRAME_TAG_LEN: usize = 16;
pub const FRAME_HEADER_LEN: usize = 1 + TRANSFER_ID_LEN + 4 + FRAME_IV_LEN;
pub const FRAME_OVERHEAD: usize = FRAME_HEADER_LEN + FRAME_TAG_LEN;

pub const AAD_MAGIC: &[u8; 3] = b"DP3";
pub const HKDF_INFO_HELLO: &[u8] = b"darkp2p/v3/hello";
pub const HKDF_INFO_TRANSFER: &[u8] = b"darkp2p/v3/transfer";

/// The protocol version carried in `hello` and `hello-ack`.
pub const PROTOCOL_VERSION: u32 = 3;

// Transfer protocol.
pub const CHUNK_SIZE: u64 = 16_000;
pub const ACK_EVERY: u64 = 64;
pub const TX_WINDOW: u64 = 256;

/// `done` (N+1) and an abort (N+2) must still fit in the uint32 seq.
pub const MAX_FILE_CHUNKS: u64 = 0xFFFF_FFFF - 2;

/// The web client's cap for receives it must buffer in memory. The desktop streams to disk.
pub const RAM_MODE_MAX_BYTES: u64 = 512 * 1024 * 1024;
pub const ACCEPT_TIMEOUT_MS: i64 = 5 * 60 * 1000;
pub const ACK_STALL_MS: i64 = 60 * 1000;
pub const COMPLETE_TIMEOUT_MS: i64 = 5 * 60 * 1000;
pub const TX_WATCHDOG_MS: i64 = 1000;
pub const HELLO_TIMEOUT_MS: i64 = 5000;

pub const ABORT_REASONS: [&str; 4] = ["user", "integrity", "disk", "timeout"];
pub const DECLINE_REASONS: [&str; 3] = ["user", "size", "busy"];

// Bounded bookkeeping.
pub const TRANSFER_KEY_CACHE_MAX: usize = 8;
pub const SEEN_TRANSFER_IDS_MAX: usize = 64;
pub const ENDED_TRANSFER_IDS_MAX: usize = 16;
pub const RX_MAX_PENDING_CHUNKS: usize = 256;
pub const RX_MAX_PENDING_CTRL: usize = 32;

/// Local send buffer above which the sender waits (DataChannel and WebSocket).
pub const HIGH_WATER: u64 = 1_048_576;

// Signaling and relay.
pub const RECONNECT_BASE_MS: i64 = 1000;
pub const RECONNECT_MAX_MS: i64 = 30_000;

/// The reconnect backoff resets only after a connection stayed up this long.
pub const RECONNECT_STABLE_MS: i64 = 10_000;
pub const FULL_RETRY_MS: i64 = 90_000;

/// Relay budget reserved per file for meta/done/ack/complete frames.
pub const RELAY_CTRL_RESERVE: u64 = 1024;

/// Below this much relay budget a room cannot complete the key handshake.
pub const RELAY_MIN_REMAINING: u64 = 4096;
pub const RELAY_BUSY_RETRY_MS: i64 = 30_000;

/// How long WebRTC may take to open the DataChannel before the relay is used instead.
pub const ICE_TIMEOUT_MS: i64 = 12_000;
