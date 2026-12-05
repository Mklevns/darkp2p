//! What is sent: one file, or a folder as a tar ([`crate::tar`]), read at the
//! offsets the transfer asks for while its SHA-256 is taken in order.

use std::fs::File;
use std::io::{self, Read, Seek, SeekFrom};
use std::path::Path;
use std::time::SystemTime;

use crate::hash::StreamHash;
use crate::tar::TarSource;

pub const TAR_MIME: &str = "application/x-tar";
pub const DEFAULT_MIME: &str = "application/octet-stream";

enum Content {
    File {
        file: File,
        modified: Option<SystemTime>,
    },
    Folder(TarSource),
}

/// A file or folder being sent.
pub struct Source {
    content: Content,
    size: u64,
    /// The name offered to the peer: the file's, or `<folder>.tar`.
    name: String,
    hash: StreamHash,
}

// Never the name.
impl std::fmt::Debug for Source {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let kind = match self.content {
            Content::File { .. } => "file",
            Content::Folder(_) => "folder",
        };
        write!(f, "Source({kind}, {} bytes)", self.size)
    }
}

impl Source {
    /// A file, or a folder (which is listed now: see [`TarSource::scan`]).
    pub fn open(path: &Path) -> io::Result<Self> {
        let base = path
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| "file".to_owned());
        let meta = std::fs::metadata(path)?;
        // A FIFO, socket or device is not opened: opening a FIFO waits for
        // a writer, and nothing could cancel it.
        if !meta.is_dir() && !meta.is_file() {
            return Err(io::Error::other("not a file or folder"));
        }
        if meta.is_dir() {
            let tar = TarSource::scan(path)?;
            return Ok(Self {
                size: tar.size(),
                content: Content::Folder(tar),
                name: format!("{base}.tar"),
                hash: StreamHash::new(),
            });
        }
        let file = File::open(path)?;
        let meta = file.metadata()?;
        Ok(Self {
            size: meta.len(),
            content: Content::File {
                file,
                modified: meta.modified().ok(),
            },
            name: base,
            hash: StreamHash::new(),
        })
    }

    pub fn size(&self) -> u64 {
        self.size
    }

    pub fn name(&self) -> &str {
        &self.name
    }

    pub fn mime(&self) -> &'static str {
        match self.content {
            Content::File { .. } => DEFAULT_MIME,
            Content::Folder(_) => TAR_MIME,
        }
    }

    /// Links and devices left out of a folder.
    pub fn skipped(&self) -> u64 {
        match &self.content {
            Content::File { .. } => 0,
            Content::Folder(tar) => tar.skipped,
        }
    }

    /// Exactly `length` bytes from `offset`. Fails if the content is shorter
    /// than it was at [`Source::open`], or, at its last byte, if the file's
    /// size or modification time is no longer what it was.
    pub fn read_at(&mut self, offset: u64, length: usize) -> io::Result<Vec<u8>> {
        let bytes = match &mut self.content {
            Content::Folder(tar) => tar.read_at(offset, length)?,
            Content::File { file, modified } => {
                file.seek(SeekFrom::Start(offset))?;
                let mut buf = vec![0u8; length];
                file.read_exact(&mut buf).map_err(changed)?;
                if offset + length as u64 == self.size {
                    let meta = file.metadata()?;
                    if meta.len() != self.size || meta.modified().ok() != *modified {
                        return Err(changed(io::ErrorKind::InvalidData.into()));
                    }
                }
                buf
            }
        };
        self.hash.update_at(offset, &bytes);
        Ok(bytes)
    }

    /// The SHA-256 of what was sent, once every byte was read.
    pub fn sha256(&self) -> Option<String> {
        self.hash.finish(self.size)
    }
}

fn changed(e: io::Error) -> io::Error {
    io::Error::new(e.kind(), "the file changed while it was sent")
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    #[test]
    fn a_file_is_read_exactly_and_hashed() {
        let dir = crate::test_dir();
        fs::write(dir.join("f"), b"abc").unwrap();
        let mut s = Source::open(&dir.join("f")).unwrap();
        assert_eq!((s.size(), s.name(), s.mime()), (3, "f", DEFAULT_MIME));
        assert_eq!(format!("{s:?}"), "Source(file, 3 bytes)");
        assert_eq!(s.read_at(0, 2).unwrap(), b"ab");
        assert_eq!(s.sha256(), None);
        assert_eq!(s.read_at(2, 1).unwrap(), b"c");
        assert_eq!(
            s.sha256().as_deref(),
            Some("ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad")
        );
        assert!(s.read_at(2, 5).is_err());
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn a_file_that_changes_before_its_end_is_refused() {
        let dir = crate::test_dir();
        let path = dir.join("f");
        fs::write(&path, b"0123456789").unwrap();
        let mut s = Source::open(&path).unwrap();
        assert!(s.read_at(0, 5).is_ok());
        fs::write(&path, b"0123456789ABC").unwrap(); // grew
        assert!(s.read_at(5, 5).is_err());
        let mut s = Source::open(&path).unwrap();
        fs::write(&path, b"0123").unwrap(); // shrank
        assert!(s.read_at(0, 13).is_err());
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn a_folder_goes_as_a_tar() {
        let dir = crate::test_dir();
        let root = dir.join("docs");
        fs::create_dir(&root).unwrap();
        fs::write(root.join("a"), b"x").unwrap();
        let mut s = Source::open(&root).unwrap();
        assert_eq!((s.name(), s.mime()), ("docs.tar", TAR_MIME));
        let size = s.size() as usize;
        s.read_at(0, size).unwrap();
        assert!(s.sha256().is_some());
        fs::remove_dir_all(dir).unwrap();
    }

    /// A FIFO is refused at once, never opened (which would wait for a writer).
    #[cfg(unix)]
    #[test]
    fn special_files_are_refused_without_opening() {
        let dir = crate::test_dir();
        let fifo = dir.join("pipe");
        let made = std::process::Command::new("mkfifo")
            .arg(&fifo)
            .status()
            .unwrap();
        assert!(made.success());
        assert!(Source::open(&fifo).is_err());
        fs::remove_dir_all(dir).unwrap();
    }
}
