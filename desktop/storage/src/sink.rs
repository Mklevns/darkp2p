//! A received file: written to a hidden part file in the destination, then
//! made durable and given a free final name once the transfer is verified.
//! A part file that is not committed is deleted, whatever ends the transfer.

use std::fs::{self, File, OpenOptions};
use std::io::{self, BufWriter, Write};
use std::path::{Path, PathBuf};

use crate::hash::StreamHash;
use crate::names;

/// Bytes held in memory before they go to the disk. The transfer's own window
/// bounds how many chunks wait before this buffer.
pub const WRITE_BUFFER_BYTES: usize = 1024 * 1024;

/// Where a part file's bytes go: a file, or a test double.
pub trait Store: Write + Send {
    /// Flush to the disk (`fsync`).
    fn sync(&mut self) -> io::Result<()>;
}

impl Store for File {
    fn sync(&mut self) -> io::Result<()> {
        self.sync_all()
    }
}

/// A file being received.
pub struct PartFile {
    out: Option<BufWriter<Box<dyn Store>>>,
    tmp: PathBuf,
    dir: PathBuf,
    name: String,
    hash: StreamHash,
}

// Never the name or the paths (they hold the name).
impl std::fmt::Debug for PartFile {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "PartFile({} bytes)", self.hash.len())
    }
}

/// A committed file.
pub struct Saved {
    pub path: PathBuf,
    pub size: u64,
    /// Lowercase hex SHA-256 of the content.
    pub sha256: String,
}

impl std::fmt::Debug for Saved {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Saved({} bytes)", self.size)
    }
}

impl PartFile {
    /// A new part file in `dir` (from [`names::destination`]) for a file the
    /// sender named `name`.
    pub fn create(dir: &Path, name: &str) -> io::Result<Self> {
        Self::create_with(dir, name, |path| {
            let file = OpenOptions::new().write(true).create_new(true).open(path)?;
            Ok(Box::new(file))
        })
    }

    /// As [`PartFile::create`], with `open` making the store at the part file's path.
    pub fn create_with(
        dir: &Path,
        name: &str,
        open: impl FnOnce(&Path) -> io::Result<Box<dyn Store>>,
    ) -> io::Result<Self> {
        let tmp = dir.join(names::temp_name(".part")?);
        let store = open(&tmp)?;
        Ok(Self {
            out: Some(BufWriter::with_capacity(WRITE_BUFFER_BYTES, store)),
            tmp,
            dir: dir.to_owned(),
            name: names::safe_file_name(name),
            hash: StreamHash::new(),
        })
    }

    pub fn write(&mut self, bytes: &[u8]) -> io::Result<()> {
        let out = self
            .out
            .as_mut()
            .ok_or_else(|| io::Error::other("part file closed"))?;
        out.write_all(bytes)?;
        self.hash.update(bytes);
        Ok(())
    }

    pub fn written(&self) -> u64 {
        self.hash.len()
    }

    /// Flushes and syncs the content, reserves a free final name and moves
    /// the part file there. On failure the part file is deleted.
    pub fn commit(mut self) -> io::Result<Saved> {
        let result = self.finish();
        if result.is_err() {
            self.remove();
        }
        result
    }

    fn finish(&mut self) -> io::Result<Saved> {
        let out = self
            .out
            .take()
            .ok_or_else(|| io::Error::other("part file closed"))?;
        let mut store = out.into_inner().map_err(|e| e.into_error())?;
        store.sync()?;
        drop(store);
        let size = self.hash.len();
        let sha256 = self
            .hash
            .finish(size)
            .ok_or_else(|| io::Error::other("incomplete hash"))?;
        let path = names::reserve_file(&self.dir, &self.name)?;
        if let Err(e) = fs::rename(&self.tmp, &path) {
            let _ = fs::remove_file(&path);
            return Err(e);
        }
        sync_dir(&self.dir);
        Ok(Saved { path, size, sha256 })
    }

    /// Deletes the part file.
    pub fn discard(mut self) {
        self.remove();
    }

    fn remove(&mut self) {
        self.out = None;
        let _ = fs::remove_file(&self.tmp);
    }
}

impl Drop for PartFile {
    fn drop(&mut self) {
        if self.out.is_some() {
            self.remove();
        }
    }
}

/// Makes the rename durable where the platform allows syncing a directory.
fn sync_dir(dir: &Path) {
    #[cfg(unix)]
    if let Ok(d) = File::open(dir) {
        let _ = d.sync_all();
    }
    #[cfg(not(unix))]
    let _ = dir;
}

#[cfg(test)]
mod tests {
    use super::*;

    fn names_in(dir: &Path) -> Vec<String> {
        let mut v: Vec<_> = fs::read_dir(dir)
            .unwrap()
            .map(|e| e.unwrap().file_name().into_string().unwrap())
            .collect();
        v.sort();
        v
    }

    #[test]
    fn a_file_appears_only_when_committed_and_never_overwrites() {
        let dir = crate::test_dir();
        fs::write(dir.join("a.txt"), b"old").unwrap();
        let mut part = PartFile::create(&dir, "a.txt").unwrap();
        part.write(b"a").unwrap();
        part.write(b"bc").unwrap();
        assert_eq!(names_in(&dir).len(), 2); // a.txt and the part file
        let saved = part.commit().unwrap();
        assert_eq!(saved.path, dir.join("a (2).txt"));
        assert_eq!(saved.size, 3);
        assert_eq!(
            saved.sha256,
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
        assert_eq!(fs::read(dir.join("a.txt")).unwrap(), b"old");
        assert_eq!(fs::read(&saved.path).unwrap(), b"abc");
        assert_eq!(format!("{saved:?}"), "Saved(3 bytes)");

        let mut part = PartFile::create(&dir, "../b.bin").unwrap();
        part.write(b"partial").unwrap();
        part.discard();
        let dropped = PartFile::create(&dir, "c").unwrap();
        drop(dropped);
        assert_eq!(names_in(&dir), ["a (2).txt", "a.txt"]);
        fs::remove_dir_all(dir).unwrap();
    }

    /// A store on a disk that fills after `room` bytes.
    struct FullDisk {
        file: File,
        room: usize,
    }

    impl Write for FullDisk {
        fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
            if buf.len() > self.room {
                return Err(io::Error::from(io::ErrorKind::StorageFull));
            }
            self.room -= buf.len();
            self.file.write(buf)
        }
        fn flush(&mut self) -> io::Result<()> {
            self.file.flush()
        }
    }

    impl Store for FullDisk {
        fn sync(&mut self) -> io::Result<()> {
            self.file.sync_all()
        }
    }

    #[test]
    fn a_full_disk_fails_the_write_or_the_commit_and_leaves_nothing() {
        let dir = crate::test_dir();
        let full = |room| {
            move |path: &Path| -> io::Result<Box<dyn Store>> {
                let file = OpenOptions::new().write(true).create_new(true).open(path)?;
                Ok(Box::new(FullDisk { file, room }))
            }
        };
        // Past the buffer: the write itself fails.
        let mut part = PartFile::create_with(&dir, "big", full(1000)).unwrap();
        let chunk = vec![7u8; 16_000];
        let mut failed = None;
        for _ in 0..200 {
            if let Err(e) = part.write(&chunk) {
                failed = Some(e.kind());
                break;
            }
        }
        assert_eq!(failed, Some(io::ErrorKind::StorageFull));
        drop(part);
        // Within the buffer: the flush at commit fails.
        let mut part = PartFile::create_with(&dir, "small", full(10)).unwrap();
        part.write(&[1; 100]).unwrap();
        assert_eq!(
            part.commit().unwrap_err().kind(),
            io::ErrorKind::StorageFull
        );
        assert!(names_in(&dir).is_empty());
        fs::remove_dir_all(dir).unwrap();
    }
}
