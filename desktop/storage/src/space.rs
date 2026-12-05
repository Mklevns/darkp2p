//! Whether a file can fit before it is accepted.

use std::io;
use std::path::Path;

/// Kept free beyond the file itself, so a receive never fills the disk.
pub const RESERVE_BYTES: u64 = 64 * 1024 * 1024;

/// Bytes this process may still write under `dir`.
pub fn available(dir: &Path) -> io::Result<u64> {
    fs4::available_space(dir)
}

/// Whether `size` bytes (times `copies`, for a folder unpacked beside its
/// archive) fit under `dir` with [`RESERVE_BYTES`] to spare.
pub fn fits(dir: &Path, size: u64, copies: u64) -> io::Result<bool> {
    let Some(need) = size
        .checked_mul(copies)
        .and_then(|n| n.checked_add(RESERVE_BYTES))
    else {
        return Ok(false);
    };
    Ok(need <= available(dir)?)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn small_fits_and_absurd_does_not() {
        let dir = std::env::temp_dir();
        assert!(available(&dir).unwrap() > 0);
        assert!(fits(&dir, 1, 1).unwrap());
        assert!(!fits(&dir, u64::MAX / 2, 1).unwrap());
        assert!(!fits(&dir, u64::MAX, 2).unwrap());
    }
}
