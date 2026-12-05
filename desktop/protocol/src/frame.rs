//! Keys and the v3 frame codec.
//!
//! Frame: `type(1) | transferId(16) | seq(4, BE) | iv(12) | ciphertext || tag(16)`.
//! AAD: `"DP3" | type | senderRole | transferId | seq`. The sender's role is not
//! on the wire: the receiver supplies the peer's, so a reflected frame fails.

use std::sync::Arc;

use aes_gcm::aead::{Aead, Payload};
use aes_gcm::{Aes256Gcm, KeyInit, Nonce};
use hkdf::Hkdf;
use sha2::Sha256;
use zeroize::{Zeroize, ZeroizeOnDrop, Zeroizing};

use crate::bytes;
use crate::constants::*;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum FrameType {
    Hello,
    Ctrl,
    Data,
}

impl FrameType {
    pub fn wire(self) -> u8 {
        match self {
            FrameType::Hello => FRAME_TYPE_HELLO,
            FrameType::Ctrl => FRAME_TYPE_CTRL,
            FrameType::Data => FRAME_TYPE_DATA,
        }
    }

    pub fn from_wire(wire: u8) -> Option<Self> {
        match wire {
            FRAME_TYPE_HELLO => Some(FrameType::Hello),
            FRAME_TYPE_CTRL => Some(FrameType::Ctrl),
            FRAME_TYPE_DATA => Some(FrameType::Data),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Role {
    Initiator,
    Responder,
}

impl Role {
    pub fn wire(self) -> u8 {
        match self {
            Role::Initiator => ROLE_INITIATOR,
            Role::Responder => ROLE_RESPONDER,
        }
    }

    pub fn from_wire(wire: u8) -> Option<Self> {
        match wire {
            ROLE_INITIATOR => Some(Role::Initiator),
            ROLE_RESPONDER => Some(Role::Responder),
            _ => None,
        }
    }

    pub fn peer(self) -> Self {
        match self {
            Role::Initiator => Role::Responder,
            Role::Responder => Role::Initiator,
        }
    }
}

/// A 16-byte transfer ID.
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub struct TransferId([u8; TRANSFER_ID_LEN]);

impl TransferId {
    pub fn new(bytes: [u8; TRANSFER_ID_LEN]) -> Self {
        Self(bytes)
    }

    pub fn from_slice(bytes: &[u8]) -> Option<Self> {
        Some(Self(bytes.try_into().ok()?))
    }

    pub fn bytes(&self) -> &[u8; TRANSFER_ID_LEN] {
        &self.0
    }

    pub fn hex(&self) -> String {
        bytes::to_hex(&self.0)
    }
}

impl std::fmt::Debug for TransferId {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "TransferId({}…)", &self.hex()[..8])
    }
}

/// The 32-byte secret from the room link. Input keying material only: never
/// used as a cipher key. Overwritten when dropped.
#[derive(Clone, Zeroize, ZeroizeOnDrop)]
pub struct RoomKey([u8; ROOM_KEY_LEN]);

impl RoomKey {
    pub fn new(bytes: [u8; ROOM_KEY_LEN]) -> Self {
        Self(bytes)
    }

    pub fn from_slice(bytes: &[u8]) -> Option<Self> {
        Some(Self(bytes.try_into().ok()?))
    }

    /// The key as it appears in the share link.
    pub fn to_base64url(&self) -> String {
        bytes::base64url_encode(&self.0)
    }

    pub(crate) fn derive(&self, salt: &[u8], info: &[u8]) -> AeadKey {
        let raw = self.derive_bytes::<32>(salt, info);
        AeadKey::from_raw(&raw)
    }

    pub(crate) fn derive_bytes<const N: usize>(
        &self,
        salt: &[u8],
        info: &[u8],
    ) -> Zeroizing<[u8; N]> {
        hkdf_sha256(&self.0, salt, info)
    }
}

impl std::fmt::Debug for RoomKey {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("RoomKey(***)")
    }
}

/// HKDF-SHA256 (RFC 5869), as Web Crypto's `HKDF` derives bits. An empty salt
/// means HashLen zero bytes, which HMAC treats the same way.
pub fn hkdf_sha256<const N: usize>(ikm: &[u8], salt: &[u8], info: &[u8]) -> Zeroizing<[u8; N]> {
    let mut out = Zeroizing::new([0u8; N]);
    Hkdf::<Sha256>::new(Some(salt), ikm)
        .expand(info, out.as_mut())
        .expect("HKDF-SHA256 output of at most 32 bytes is always valid");
    out
}

/// An AES-256-GCM frame key.
#[derive(Clone)]
pub struct AeadKey(Aes256Gcm);

impl AeadKey {
    /// From a raw 32-byte key (test vectors list raw keys).
    pub fn from_raw(raw: &[u8; 32]) -> Self {
        Self(Aes256Gcm::new(raw.into()))
    }
}

impl std::fmt::Debug for AeadKey {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("AeadKey(***)")
    }
}

/// Both peers' hello nonces; the initiator's first, whoever computes the key.
#[derive(Clone, Zeroize, ZeroizeOnDrop)]
pub struct SessionNonces {
    pub(crate) init: [u8; SESSION_NONCE_LEN],
    pub(crate) resp: [u8; SESSION_NONCE_LEN],
}

impl SessionNonces {
    pub fn new(init: [u8; SESSION_NONCE_LEN], resp: [u8; SESSION_NONCE_LEN]) -> Self {
        Self { init, resp }
    }

    pub fn from_slices(init: &[u8], resp: &[u8]) -> Option<Self> {
        Some(Self {
            init: init.try_into().ok()?,
            resp: resp.try_into().ok()?,
        })
    }
}

impl std::fmt::Debug for SessionNonces {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("SessionNonces(***)")
    }
}

/// Key of a HELLO frame: the room key only (no session exists yet).
pub fn hello_key(room: &RoomKey, id: &TransferId) -> AeadKey {
    room.derive(id.bytes(), HKDF_INFO_HELLO)
}

/// Key of a CTRL or DATA frame: bound to the transfer and both session nonces.
pub fn transfer_key(room: &RoomKey, id: &TransferId, nonces: &SessionNonces) -> AeadKey {
    let mut salt = Zeroizing::new([0u8; TRANSFER_ID_LEN + 2 * SESSION_NONCE_LEN]);
    salt[..TRANSFER_ID_LEN].copy_from_slice(id.bytes());
    salt[TRANSFER_ID_LEN..TRANSFER_ID_LEN + SESSION_NONCE_LEN].copy_from_slice(&nonces.init);
    salt[TRANSFER_ID_LEN + SESSION_NONCE_LEN..].copy_from_slice(&nonces.resp);
    room.derive(salt.as_ref(), HKDF_INFO_TRANSFER)
}

/// One session's transfer keys: at most `max`, the least recently used evicted.
#[derive(Debug, Clone)]
pub struct TransferKeyCache {
    room: RoomKey,
    nonces: SessionNonces,
    max: usize,
    // Oldest first; a lookup moves the entry to the end.
    entries: Vec<(TransferId, Arc<AeadKey>)>,
}

impl TransferKeyCache {
    pub fn new(room: RoomKey, nonces: SessionNonces, max: usize) -> Self {
        Self {
            room,
            nonces,
            max: max.max(1),
            entries: Vec::new(),
        }
    }

    pub fn get(&mut self, id: &TransferId) -> Arc<AeadKey> {
        if let Some(i) = self.entries.iter().position(|(k, _)| k == id) {
            let entry = self.entries.remove(i);
            let key = entry.1.clone();
            self.entries.push(entry);
            return key;
        }
        let key = Arc::new(transfer_key(&self.room, id, &self.nonces));
        self.entries.push((*id, key.clone()));
        while self.entries.len() > self.max {
            self.entries.remove(0);
        }
        key
    }
}

/// Why a frame was not accepted. [`FrameError::code`] is the web client's `FrameError.code`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FrameError {
    Malformed(&'static str),
    Legacy,
    Auth,
    /// Refused by the key lookup before decryption.
    Rejected(&'static str),
    /// No session yet.
    Stale,
    /// A frame of an ended transfer.
    Dropped,
}

impl FrameError {
    pub fn code(&self) -> &'static str {
        match self {
            FrameError::Malformed(_) => "malformed",
            FrameError::Legacy => "legacy",
            FrameError::Auth => "auth",
            FrameError::Rejected(_) => "rejected",
            FrameError::Stale => "stale",
            FrameError::Dropped => "dropped",
        }
    }
}

impl std::fmt::Display for FrameError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            FrameError::Malformed(m) | FrameError::Rejected(m) => write!(f, "{}: {m}", self.code()),
            _ => f.write_str(self.code()),
        }
    }
}

impl std::error::Error for FrameError {}

pub struct DecodedFrame {
    pub frame_type: FrameType,
    pub transfer_id: TransferId,
    pub seq: u64,
    pub payload: Vec<u8>,
}

// The payload is plaintext (file data, chat text, metadata): only its length.
impl std::fmt::Debug for DecodedFrame {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "DecodedFrame {{ frame_type: {:?}, seq: {}, payload: {} bytes, .. }}",
            self.frame_type,
            self.seq,
            self.payload.len()
        )
    }
}

pub const MAX_SEQ: u64 = 0xFFFF_FFFF;

pub fn aad(frame_type: FrameType, sender: Role, id: &TransferId, seq: u64) -> [u8; 25] {
    aad_wire(frame_type.wire(), sender, id, seq as u32)
}

fn aad_wire(type_wire: u8, sender: Role, id: &TransferId, seq: u32) -> [u8; 25] {
    let mut out = [0u8; 25];
    out[..3].copy_from_slice(AAD_MAGIC);
    out[3] = type_wire;
    out[4] = sender.wire();
    out[5..21].copy_from_slice(id.bytes());
    out[21..].copy_from_slice(&seq.to_be_bytes());
    out
}

/// Seals one frame. `iv` must never repeat under `key`: callers pass fresh
/// random bytes; only test vectors fix it.
pub fn encode(
    frame_type: FrameType,
    role: Role,
    id: &TransferId,
    seq: u64,
    payload: &[u8],
    key: &AeadKey,
    iv: &[u8; FRAME_IV_LEN],
) -> Result<Vec<u8>, FrameError> {
    if seq > MAX_SEQ {
        return Err(FrameError::Malformed("seq must be a uint32"));
    }
    let aad = aad(frame_type, role, id, seq);
    let ct = key
        .0
        .encrypt(
            &Nonce::from(*iv),
            Payload {
                msg: payload,
                aad: &aad,
            },
        )
        .map_err(|_| FrameError::Malformed("payload too large"))?;
    let mut out = Vec::with_capacity(FRAME_HEADER_LEN + ct.len());
    out.push(frame_type.wire());
    out.extend_from_slice(id.bytes());
    out.extend_from_slice(&(seq as u32).to_be_bytes());
    out.extend_from_slice(iv);
    out.extend_from_slice(&ct);
    Ok(out)
}

/// Opens one frame sent by a peer with role `peer_role`. `key_lookup` runs
/// before decryption and may refuse the frame.
pub fn decode<K, F>(
    bytes: &[u8],
    peer_role: Role,
    mut key_lookup: F,
) -> Result<DecodedFrame, FrameError>
where
    K: std::ops::Deref<Target = AeadKey>,
    F: FnMut(&TransferId, FrameType, u64) -> Result<K, FrameError>,
{
    let Some(&type_wire) = bytes.first() else {
        return Err(FrameError::Malformed("Empty frame"));
    };
    if LEGACY_FRAME_TYPES.contains(&type_wire) {
        return Err(FrameError::Legacy);
    }
    let frame_type =
        FrameType::from_wire(type_wire).ok_or(FrameError::Malformed("Unknown frame type"))?;
    if bytes.len() < FRAME_OVERHEAD {
        return Err(FrameError::Malformed("Truncated frame"));
    }
    let id = TransferId::from_slice(&bytes[1..1 + TRANSFER_ID_LEN])
        .ok_or(FrameError::Malformed("Truncated frame"))?;
    let seq_bytes: [u8; 4] = bytes[1 + TRANSFER_ID_LEN..5 + TRANSFER_ID_LEN]
        .try_into()
        .map_err(|_| FrameError::Malformed("Truncated frame"))?;
    let seq = u32::from_be_bytes(seq_bytes);
    let key = key_lookup(&id, frame_type, u64::from(seq))?;
    let iv: [u8; FRAME_IV_LEN] = bytes[FRAME_HEADER_LEN - FRAME_IV_LEN..FRAME_HEADER_LEN]
        .try_into()
        .map_err(|_| FrameError::Malformed("Truncated frame"))?;
    let aad = aad_wire(type_wire, peer_role, &id, seq);
    let payload = key
        .0
        .decrypt(
            &Nonce::from(iv),
            Payload {
                msg: &bytes[FRAME_HEADER_LEN..],
                aad: &aad,
            },
        )
        .map_err(|_| FrameError::Auth)?;
    Ok(DecodedFrame {
        frame_type,
        transfer_id: id,
        seq: u64::from(seq),
        payload,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A dropped key leaves no AES key schedule behind.
    #[test]
    fn the_aes_key_schedule_is_wiped_on_drop() {
        fn wiped_on_drop<T: zeroize::ZeroizeOnDrop>() {}
        wiped_on_drop::<aes::Aes256>();
    }

    #[test]
    fn decoded_frame_debug_shows_only_the_payload_length() {
        let frame = DecodedFrame {
            frame_type: FrameType::Data,
            transfer_id: TransferId::new([7; TRANSFER_ID_LEN]),
            seq: 3,
            payload: b"secret".to_vec(),
        };
        let shown = format!("{frame:?}");
        assert!(
            !shown.contains("secret") && !shown.contains("115"),
            "{shown}"
        );
        assert!(shown.contains("payload: 6 bytes"), "{shown}");
    }
}
