//! The files a room reads and writes, through the storage crate: an incoming
//! file goes to a hidden part file and gets its final name only once the
//! machine has verified it. As the CLI's, for the app.

use std::io;
use std::path::PathBuf;

use storage::sink::{PartFile, Saved};
use storage::source::Source;
use transport::TransferIo;

pub struct AppIo {
    outgoing: Option<Source>,
    /// The accepted offer's transfer number and its part file.
    incoming: Option<(u64, PartFile)>,
    dir: PathBuf,
    /// The last file saved, until the session reads it.
    pub last_saved: Option<Saved>,
}

// No paths: the destination and the files' paths hold names.
impl std::fmt::Debug for AppIo {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AppIo")
            .field("outgoing", &self.outgoing)
            .field("incoming", &self.incoming.as_ref().map(|(_, p)| p))
            .finish_non_exhaustive()
    }
}

impl AppIo {
    /// `dir` as [`storage::names::destination`] gives it.
    pub fn new(dir: PathBuf) -> Self {
        Self {
            outgoing: None,
            incoming: None,
            dir,
            last_saved: None,
        }
    }

    /// Where the next accepted file goes; a part file already open stays put.
    pub fn set_dir(&mut self, dir: PathBuf) {
        self.dir = dir;
    }

    pub fn set_outgoing(&mut self, source: Source) {
        self.outgoing = Some(source);
    }

    pub fn outgoing_sha256(&self) -> Option<String> {
        self.outgoing.as_ref().and_then(Source::sha256)
    }

    /// Opens a part file for the accepted offer `transfer` (the snapshot's
    /// number for it), named `name` as the sender gave it.
    pub fn prepare_incoming(&mut self, transfer: u64, name: &str) -> io::Result<()> {
        self.incoming = Some((transfer, PartFile::create(&self.dir, name)?));
        Ok(())
    }

    /// The part file of `transfer`, taken. A job left from an earlier
    /// transfer (interrupted, then offered again) finds none.
    fn take_part(&mut self, transfer: u64) -> Option<PartFile> {
        if self.incoming.as_ref().is_some_and(|(t, _)| *t == transfer) {
            self.incoming.take().map(|(_, part)| part)
        } else {
            None
        }
    }
}

impl TransferIo for AppIo {
    fn read(&mut self, _transfer: u64, offset: u64, length: usize) -> io::Result<Vec<u8>> {
        self.outgoing
            .as_mut()
            .ok_or_else(|| io::Error::other("no outgoing file"))?
            .read_at(offset, length)
    }

    fn write(&mut self, transfer: u64, bytes: &[u8]) -> io::Result<()> {
        match self.incoming.as_mut() {
            Some((t, part)) if *t == transfer => part.write(bytes),
            _ => Err(io::Error::other("no incoming file for this transfer")),
        }
    }

    fn commit(&mut self, transfer: u64) -> io::Result<()> {
        let part = self
            .take_part(transfer)
            .ok_or_else(|| io::Error::other("no incoming file for this transfer"))?;
        self.last_saved = Some(part.commit()?);
        Ok(())
    }

    fn discard(&mut self, transfer: u64) -> io::Result<()> {
        if let Some(part) = self.take_part(transfer) {
            part.discard();
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    #[test]
    fn a_file_appears_only_when_committed() {
        let dir = std::env::temp_dir().join(storage::names::temp_name("-app").unwrap());
        fs::create_dir(&dir).unwrap();
        let dir = storage::names::destination(&dir).unwrap();
        let mut io = AppIo::new(dir.clone());
        io.prepare_incoming(1, "../a.txt").unwrap();
        io.write(1, b"abc").unwrap();
        io.commit(1).unwrap();
        let saved = io.last_saved.take().unwrap();
        assert_eq!(saved.path, dir.join("_a.txt"));
        io.prepare_incoming(2, "b").unwrap();
        io.write(2, b"x").unwrap();
        io.discard(2).unwrap();
        assert_eq!(fs::read_dir(&dir).unwrap().count(), 1);
        assert!(!format!("{io:?}").contains("a.txt"));
        fs::remove_dir_all(dir).unwrap();
    }
}
