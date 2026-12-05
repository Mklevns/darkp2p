//! SHA-256 of a file computed while it streams, for people to compare: the
//! frames are already authenticated by AES-GCM, so the protocol needs none.

use sha2::{Digest, Sha256};

/// A running SHA-256 over bytes that arrive in order from offset 0.
#[derive(Clone, Default)]
pub struct StreamHash {
    hasher: Sha256,
    next: u64,
    /// A read skipped ahead: the bytes in between were never hashed.
    broken: bool,
}

// The state is derived from file content: show only how far it got.
impl std::fmt::Debug for StreamHash {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "StreamHash({} bytes)", self.next)
    }
}

impl StreamHash {
    pub fn new() -> Self {
        Self::default()
    }

    /// Bytes read at `offset`. A read of bytes already hashed (a retry) adds
    /// only what is new; a read past a gap ends the hash.
    pub fn update_at(&mut self, offset: u64, bytes: &[u8]) {
        if self.broken {
            return;
        }
        if offset > self.next {
            self.broken = true;
            return;
        }
        let already = (self.next - offset) as usize;
        if already < bytes.len() {
            self.hasher.update(&bytes[already..]);
            self.next += (bytes.len() - already) as u64;
        }
    }

    /// Bytes in order (a sink).
    pub fn update(&mut self, bytes: &[u8]) {
        self.update_at(self.next, bytes);
    }

    pub fn len(&self) -> u64 {
        self.next
    }

    pub fn is_empty(&self) -> bool {
        self.next == 0
    }

    /// The digest in lowercase hex, if every byte up to `size` was hashed.
    pub fn finish(&self, size: u64) -> Option<String> {
        (!self.broken && self.next == size).then(|| to_hex(&self.hasher.clone().finalize()))
    }
}

pub fn to_hex(bytes: &[u8]) -> String {
    const DIGITS: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        out.push(DIGITS[(b >> 4) as usize] as char);
        out.push(DIGITS[(b & 15) as usize] as char);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    const ABC: &str = "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad";

    #[test]
    fn known_digest() {
        let mut h = StreamHash::new();
        h.update(b"a");
        h.update(b"bc");
        assert_eq!(h.finish(3).as_deref(), Some(ABC));
        assert_eq!(h.finish(4), None);
        assert_eq!(format!("{h:?}"), "StreamHash(3 bytes)");
    }

    #[test]
    fn retries_overlap_and_gaps_break() {
        let mut h = StreamHash::new();
        h.update_at(0, b"ab");
        h.update_at(0, b"ab"); // the same chunk read again
        h.update_at(1, b"bc"); // overlapping
        assert_eq!(h.finish(3).as_deref(), Some(ABC));
        let mut gap = StreamHash::new();
        gap.update_at(1, b"bc");
        gap.update_at(0, b"abc");
        assert_eq!(gap.finish(3), None);
    }
}
