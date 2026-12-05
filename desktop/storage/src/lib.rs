//! Files on this machine: received files streamed to part files, sent files
//! and folders read in place, their SHA-256, free space, safe names and tar.
//!
//! Descriptions (`Debug`) never show a file name, a path or content.

pub mod hash;
pub mod names;
pub mod sink;
pub mod source;
pub mod space;
pub mod tar;

/// A new empty directory for one test.
#[cfg(test)]
pub(crate) fn test_dir() -> std::path::PathBuf {
    let dir = std::env::temp_dir().join(names::temp_name("-test").unwrap());
    std::fs::create_dir(&dir).unwrap();
    names::destination(&dir).unwrap()
}
