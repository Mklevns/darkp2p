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
    incoming: Option<PartFile>,
    dir: PathBuf,
    /// The files received so far (`receive` reports how many).
    pub saved: Vec<Saved>,
}

// No paths: the destination and the saved files' paths hold names.
impl std::fmt::Debug for CliIo {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CliIo")
            .field("outgoing", &self.outgoing)
            .field("incoming", &self.incoming)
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

    /// The SHA-256 of the file just sent, once all of it was read.
    pub fn outgoing_sha256(&self) -> Option<String> {
        self.outgoing.as_ref().and_then(Source::sha256)
    }

    /// Opens a part file for an accepted offer named `name` (as the sender gave it).
    pub fn prepare_incoming(&mut self, name: &str) -> io::Result<()> {
        self.incoming = Some(PartFile::create(&self.dir, name)?);
        Ok(())
    }

    fn part(&mut self) -> io::Result<&mut PartFile> {
        self.incoming
            .as_mut()
            .ok_or_else(|| io::Error::other("no incoming file"))
    }
}

impl TransferIo for CliIo {
    fn read(&mut self, _transfer: u64, offset: u64, length: usize) -> io::Result<Vec<u8>> {
        self.outgoing
            .as_mut()
            .ok_or_else(|| io::Error::other("no outgoing file"))?
            .read_at(offset, length)
    }

    fn write(&mut self, _transfer: u64, bytes: &[u8]) -> io::Result<()> {
        self.part()?.write(bytes)
    }

    fn commit(&mut self, _transfer: u64) -> io::Result<()> {
        let part = self
            .incoming
            .take()
            .ok_or_else(|| io::Error::other("no incoming file"))?;
        self.saved.push(part.commit()?);
        Ok(())
    }

    fn discard(&mut self, _transfer: u64) -> io::Result<()> {
        if let Some(part) = self.incoming.take() {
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
        io.prepare_incoming("../a.txt").unwrap();
        io.write(1, b"new ").unwrap();
        io.write(1, b"bytes").unwrap();
        io.commit(1).unwrap();
        assert_eq!(io.saved[0].path, dir.join("_a.txt"));
        assert_eq!(fs::read(&io.saved[0].path).unwrap(), b"new bytes");

        io.prepare_incoming("b.bin").unwrap();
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
