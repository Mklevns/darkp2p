//! The safety number: six digits both people compare out of band, so a link
//! altered in transit (two rooms joined by someone in the middle) shows.
//!
//! Commit and reveal, as in ZRTP. Each side's `hello` offers `sas` and carries
//! `sasCommit` = SHA-256("darkp2p/v3/sas-commit" ‖ sasNonce) of a fresh 32-byte
//! nonce. Its `hello-ack` reveals that nonce as `sasNonce`, only after the
//! peer's own commitment arrived, and each nonce is revealed at most once.
//!
//! The number is HKDF-SHA256 with the room key as input, salt = initNonce ‖
//! respNonce ‖ initSasNonce ‖ respSasNonce and info = "darkp2p/v3/sas:" + the
//! lowercase room ID; the first 4 bytes, big endian, modulo 10^6, shown as
//! "123 456".
//!
//! It does not help against someone who has the original link and also runs
//! the signaling server: they can join both rooms with the real key and pass
//! every frame through, and both sides then see the same number.

use sha2::{Digest, Sha256};

use crate::bytes;
use crate::frame::{RoomKey, SessionNonces};

pub const NONCE_LEN: usize = 32;
pub const COMMIT_LEN: usize = 32;

const COMMIT_PREFIX: &[u8] = b"darkp2p/v3/sas-commit";
const INFO_PREFIX: &str = "darkp2p/v3/sas:";

pub fn commit(sas_nonce: &[u8; NONCE_LEN]) -> [u8; COMMIT_LEN] {
    let mut digest = Sha256::new();
    digest.update(COMMIT_PREFIX);
    digest.update(sas_nonce);
    digest.finalize().into()
}

/// True when `sas_nonce` is the nonce behind `commitment`.
pub fn opens(commitment: &[u8], sas_nonce: &[u8]) -> bool {
    let Ok(nonce) = <&[u8; NONCE_LEN]>::try_from(sas_nonce) else {
        return false;
    };
    commitment.len() == COMMIT_LEN && bytes::constant_time_eq(&commit(nonce), commitment)
}

/// None when `room_id` is not 16 to 64 hex digits.
pub fn number(
    room_key: &RoomKey,
    room_id: &str,
    nonces: &SessionNonces,
    init_sas_nonce: &[u8; NONCE_LEN],
    resp_sas_nonce: &[u8; NONCE_LEN],
) -> Option<String> {
    if !(16..=64).contains(&room_id.len()) || !room_id.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    let mut salt = zeroize::Zeroizing::new([0u8; 128]);
    salt[..32].copy_from_slice(&nonces.init);
    salt[32..64].copy_from_slice(&nonces.resp);
    salt[64..96].copy_from_slice(init_sas_nonce);
    salt[96..].copy_from_slice(resp_sas_nonce);
    let info = format!("{INFO_PREFIX}{}", room_id.to_ascii_lowercase());
    let bits = room_key.derive_bytes::<4>(salt.as_ref(), info.as_bytes());
    let digits = format!("{:06}", u32::from_be_bytes(*bits) % 1_000_000);
    Some(format!("{} {}", &digits[..3], &digits[3..]))
}

/// What the room screen shows for the safety number of a verified session.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SafetyNumber {
    /// Six digits as "123 456".
    Shown(String),
    /// The peer's client does not offer the safety number.
    PeerTooOld,
    /// The session was renewed without a fresh hello on one side; reconnecting both sides gives one.
    Renewed,
}
