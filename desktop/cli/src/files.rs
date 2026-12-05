//! The files `send` reads and `receive` writes, through the storage crate:
//! an incoming file goes to a hidden part file and gets its final name only
//! once the machine has verified it; anything else leaves nothing behind.

use std::io;
use std::path::PathBuf;

use storage::sink::{PartFile, Saved};
use storage::source::Source;
use transport::TransferIo;

pub struct CliIo {
    outgoing: Option<Source>,
    /// The accepted offer's transfer number and its part file.
    incoming: Option<(u64, PartFile)>,
    dir: PathBuf,
    /// The files received so far (`receive` reports how many).
    pub saved: Vec<Saved>,
}

// No paths: the destination and the saved files' paths hold names.
impl std::fmt::Debug for CliIo {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CliIo")
            .field("outgoing", &self.outgoing)
            .field("incoming", &self.incoming.as_ref().map(|(_, p)| p))
            .field("saved", &self.saved.len())
            .finish_non_exhaustive()
    }
}

impl CliIo {
    /// `dir` as [`storage::names::destination`] gives it.
    pub fn new(dir: PathBuf) -> Self {
        Self {
            outgoing: None,
            incoming: None,
            dir,
            saved: Vec::new(),
        }
    }

    /// What the next `SendFile` reads from.
    pub fn set_outgoing(&mut self, source: Source) {
        self.outgoing = Some(source);
    }

    /// The name, size and type to offer the outgoing file under.
    pub fn outgoing_offer(&self) -> Option<(String, u64, String)> {
        self.outgoing
            .as_ref()
            .map(|s| (s.name().to_owned(), s.size(), s.mime().to_owned()))
    }

    /// The SHA-256 of the file just sent, once all of it was read.
    pub fn outgoing_sha256(&self) -> Option<String> {
        self.outgoing.as_ref().and_then(Source::sha256)
    }

    /// Opens a part file for the accepted offer `transfer` (the snapshot's
    /// number for it), named `name` as the sender gave it.
    pub fn prepare_incoming(&mut self, transfer: u64, name: &str) -> io::Result<()> {
        self.incoming = Some((transfer, PartFile::create(&self.dir, name)?));
        Ok(())
    }

    /// The part file of `transfer`. A job left from an earlier transfer
    /// (interrupted, then offered again) finds none: it never touches a retry's file.
    fn part(&mut self, transfer: u64) -> io::Result<&mut PartFile> {
        match self.incoming.as_mut() {
            Some((t, part)) if *t == transfer => Ok(part),
            _ => Err(io::Error::other("no incoming file for this transfer")),
        }
    }

    fn take_part(&mut self, transfer: u64) -> Option<PartFile> {
        if self.incoming.as_ref().is_some_and(|(t, _)| *t == transfer) {
            self.incoming.take().map(|(_, part)| part)
        } else {
            None
        }
    }
}

impl TransferIo for CliIo {
    fn read(&mut self, _transfer: u64, offset: u64, length: usize) -> io::Result<Vec<u8>> {
        self.outgoing
            .as_mut()
            .ok_or_else(|| io::Error::other("no outgoing file"))?
            .read_at(offset, length)
    }

    fn write(&mut self, transfer: u64, bytes: &[u8]) -> io::Result<()> {
        self.part(transfer)?.write(bytes)
    }

    fn commit(&mut self, transfer: u64) -> io::Result<()> {
        let part = self
            .take_part(transfer)
            .ok_or_else(|| io::Error::other("no incoming file for this transfer"))?;
        self.saved.push(part.commit()?);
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

    fn scratch() -> PathBuf {
        let dir = std::env::temp_dir().join(storage::names::temp_name("-cli").unwrap());
        fs::create_dir(&dir).unwrap();
        storage::names::destination(&dir).unwrap()
    }

    #[test]
    fn a_received_file_appears_only_when_committed() {
        let dir = scratch();
        let mut io = CliIo::new(dir.clone());
        io.prepare_incoming(1, "../a.txt").unwrap();
        io.write(1, b"new ").unwrap();
        io.write(1, b"bytes").unwrap();
        io.commit(1).unwrap();
        assert_eq!(io.saved[0].path, dir.join("_a.txt"));
        assert_eq!(fs::read(&io.saved[0].path).unwrap(), b"new bytes");

        io.prepare_incoming(2, "b.bin").unwrap();
        io.write(2, b"partial").unwrap();
        io.discard(2).unwrap();
        assert_eq!(fs::read_dir(&dir).unwrap().count(), 1);
        assert!(io.commit(3).is_err());
        let shown = format!("{io:?}");
        assert!(
            !shown.contains("a.txt") && !shown.contains("darkp2p-"),
            "{shown}"
        );
        fs::remove_dir_all(dir).unwrap();
    }

    /// Jobs left from an interrupted transfer never touch the retry's file.
    #[test]
    fn stale_jobs_leave_a_retry_alone() {
        let dir = scratch();
        let mut io = CliIo::new(dir.clone());
        io.prepare_incoming(1, "a.bin").unwrap();
        io.write(1, b"old").unwrap();
        // Interrupted; the sender offers it again as transfer 2.
        io.prepare_incoming(2, "a.bin").unwrap();
        assert!(io.write(1, b"stale").is_err());
        io.discard(1).unwrap();
        assert!(io.commit(1).is_err());
        io.write(2, b"new").unwrap();
        io.commit(2).unwrap();
        assert_eq!(fs::read(&io.saved[0].path).unwrap(), b"new");
        assert_eq!(fs::read_dir(&dir).unwrap().count(), 1);
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn reads_are_exact_and_hashed() {
        let dir = scratch();
        fs::write(dir.join("f"), b"abc").unwrap();
        let mut io = CliIo::new(dir.clone());
        assert!(io.read(1, 0, 1).is_err());
        io.set_outgoing(Source::open(&dir.join("f")).unwrap());
        assert_eq!(io.read(1, 0, 2).unwrap(), b"ab");
        assert!(io.read(1, 2, 3).is_err());
        assert_eq!(io.read(1, 2, 1).unwrap(), b"c");
        assert_eq!(
            io.outgoing_sha256().as_deref(),
            Some("ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad")
        );
        fs::remove_dir_all(dir).unwrap();
    }
}
