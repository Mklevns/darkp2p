//! The files `send` reads and `receive` writes.
//!
//! An incoming file is written to a hidden part file in the destination
//! directory and renamed to its final name only once the machine has verified
//! it; a transfer that ends any other way leaves nothing behind.

use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};

use transport::TransferIo;

/// Longest final name, in bytes; most file systems allow 255.
pub const MAX_NAME_BYTES: usize = 200;
/// Attempts at a free name (`name (2).ext` ...) before giving up.
pub const MAX_NAME_ATTEMPTS: u32 = 1000;

#[derive(Debug)]
struct Part {
    file: File,
    tmp: PathBuf,
    name: String,
}

#[derive(Debug, Default)]
pub struct CliIo {
    outgoing: Option<File>,
    incoming: Option<Part>,
    dir: PathBuf,
    /// Final paths of the files received so far (`receive` reports how many).
    pub saved: Vec<PathBuf>,
}

impl CliIo {
    pub fn new(dir: PathBuf) -> Self {
        Self {
            dir,
            ..Self::default()
        }
    }

    /// The file the next `SendFile` reads from.
    pub fn set_outgoing(&mut self, file: File) {
        self.outgoing = Some(file);
    }

    /// Opens a part file for an accepted offer named `name` (as the sender gave it).
    pub fn prepare_incoming(&mut self, name: &str) -> io::Result<()> {
        if let Some(old) = self.incoming.take() {
            let _ = fs::remove_file(&old.tmp);
        }
        let mut random = [0u8; 8];
        getrandom::fill(&mut random).map_err(|e| io::Error::other(e.to_string()))?;
        let tmp = self.dir.join(format!(
            ".darkp2p-{}.part",
            protocol::bytes::to_hex(&random)
        ));
        let file = OpenOptions::new().write(true).create_new(true).open(&tmp)?;
        self.incoming = Some(Part {
            file,
            tmp,
            name: safe_file_name(name),
        });
        Ok(())
    }

    fn part(&mut self) -> io::Result<&mut Part> {
        self.incoming
            .as_mut()
            .ok_or_else(|| io::Error::other("no incoming file"))
    }
}

impl TransferIo for CliIo {
    fn read(&mut self, _transfer: u64, offset: u64, length: usize) -> io::Result<Vec<u8>> {
        let file = self
            .outgoing
            .as_mut()
            .ok_or_else(|| io::Error::other("no outgoing file"))?;
        file.seek(SeekFrom::Start(offset))?;
        let mut buf = vec![0u8; length];
        file.read_exact(&mut buf)?;
        Ok(buf)
    }

    fn write(&mut self, _transfer: u64, bytes: &[u8]) -> io::Result<()> {
        self.part()?.file.write_all(bytes)
    }

    fn commit(&mut self, _transfer: u64) -> io::Result<()> {
        let part = self
            .incoming
            .take()
            .ok_or_else(|| io::Error::other("no incoming file"))?;
        let result = finish(&self.dir, &part);
        match result {
            Ok(path) => {
                self.saved.push(path);
                Ok(())
            }
            Err(e) => {
                let _ = fs::remove_file(&part.tmp);
                Err(e)
            }
        }
    }

    fn discard(&mut self, _transfer: u64) -> io::Result<()> {
        match self.incoming.take() {
            Some(part) => fs::remove_file(&part.tmp),
            None => Ok(()),
        }
    }
}

/// Makes the part file durable and gives it a free final name: the name is
/// reserved with an exclusive create, then the part file replaces it.
fn finish(dir: &Path, part: &Part) -> io::Result<PathBuf> {
    part.file.sync_all()?;
    let (stem, ext) = split_extension(&part.name);
    for n in 1..=MAX_NAME_ATTEMPTS {
        let name = if n == 1 {
            part.name.clone()
        } else {
            format!("{stem} ({n}){ext}")
        };
        let path = dir.join(&name);
        match OpenOptions::new().write(true).create_new(true).open(&path) {
            Ok(_) => {
                fs::rename(&part.tmp, &path)?;
                return Ok(path);
            }
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(e),
        }
    }
    Err(io::Error::other("no free file name"))
}

fn split_extension(name: &str) -> (&str, &str) {
    match name.rfind('.') {
        Some(i) if i > 0 && name.len() - i <= 16 => (&name[..i], &name[i..]),
        _ => (name, ""),
    }
}

/// A name that is safe to create in the destination directory on Windows,
/// macOS and Linux, whatever the sender wrote: no path separators or
/// characters Windows refuses, no control characters, no leading dot (hidden
/// files, `..`), no trailing dot or space, no reserved device name, and at
/// most [`MAX_NAME_BYTES`] bytes with the extension kept.
pub fn safe_file_name(name: &str) -> String {
    let mapped: String = name
        .chars()
        .map(|c| {
            if c.is_control() || matches!(c, '<' | '>' | ':' | '"' | '/' | '\\' | '|' | '?' | '*') {
                '_'
            } else {
                c
            }
        })
        .collect();
    let trimmed = mapped
        .trim_start_matches(|c: char| c == '.' || c.is_whitespace())
        .trim_end_matches(|c: char| c == '.' || c.is_whitespace());
    let mut out = if trimmed.is_empty() {
        "file".to_owned()
    } else {
        trimmed.to_owned()
    };
    let stem_upper = out
        .split('.')
        .next()
        .unwrap_or("")
        .trim_end()
        .to_ascii_uppercase();
    let reserved = matches!(
        stem_upper.as_str(),
        "CON" | "PRN" | "AUX" | "NUL" | "CONIN$" | "CONOUT$"
    ) || ((stem_upper.starts_with("COM") || stem_upper.starts_with("LPT"))
        && stem_upper.len() == 4
        && stem_upper.as_bytes()[3].is_ascii_digit());
    if reserved {
        out.insert(0, '_');
    }
    if out.len() > MAX_NAME_BYTES {
        let (stem, ext) = split_extension(&out);
        let ext = ext.to_owned();
        let mut cut = MAX_NAME_BYTES - ext.len();
        while !stem.is_char_boundary(cut) {
            cut -= 1;
        }
        out = format!("{}{ext}", &stem[..cut]);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_are_made_safe() {
        for (raw, want) in [
            ("report.pdf", "report.pdf"),
            ("../../etc/passwd", "_.._etc_passwd"),
            ("..", "file"),
            (".bashrc", "bashrc"),
            ("a\\b/c", "a_b_c"),
            ("what?.txt", "what_.txt"),
            ("CON", "_CON"),
            ("con.txt", "_con.txt"),
            ("com1.log", "_com1.log"),
            ("COM10", "COM10"),
            ("lpt9", "_lpt9"),
            ("name. ", "name"),
            ("tab\there", "tab_here"),
            ("", "file"),
            ("   ", "file"),
            ("été.txt", "été.txt"),
        ] {
            assert_eq!(safe_file_name(raw), want, "{raw:?}");
        }
        let long = format!("{}.tar.gz", "é".repeat(300));
        let safe = safe_file_name(&long);
        assert!(
            safe.len() <= MAX_NAME_BYTES && safe.ends_with(".gz"),
            "{safe}"
        );
    }

    fn scratch() -> PathBuf {
        let mut r = [0u8; 8];
        getrandom::fill(&mut r).unwrap();
        let dir = std::env::temp_dir().join(format!("darkp2p-cli-{}", protocol::bytes::to_hex(&r)));
        fs::create_dir(&dir).unwrap();
        dir
    }

    #[test]
    fn a_received_file_appears_only_when_committed_and_never_overwrites() {
        let dir = scratch();
        fs::write(dir.join("a.txt"), b"old").unwrap();
        let mut io = CliIo::new(dir.clone());
        io.prepare_incoming("a.txt").unwrap();
        io.write(1, b"new ").unwrap();
        io.write(1, b"bytes").unwrap();
        assert_eq!(fs::read_dir(&dir).unwrap().count(), 2); // a.txt and the part file
        io.commit(1).unwrap();
        assert_eq!(fs::read(dir.join("a.txt")).unwrap(), b"old");
        assert_eq!(fs::read(dir.join("a (2).txt")).unwrap(), b"new bytes");
        assert_eq!(io.saved, [dir.join("a (2).txt")]);

        io.prepare_incoming("b.bin").unwrap();
        io.write(2, b"partial").unwrap();
        io.discard(2).unwrap();
        let mut names: Vec<_> = fs::read_dir(&dir)
            .unwrap()
            .map(|e| e.unwrap().file_name().into_string().unwrap())
            .collect();
        names.sort();
        assert_eq!(names, ["a (2).txt", "a.txt"]);
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn reads_are_exact() {
        let dir = scratch();
        fs::write(dir.join("f"), b"0123456789").unwrap();
        let mut io = CliIo::default();
        io.set_outgoing(File::open(dir.join("f")).unwrap());
        assert_eq!(io.read(1, 2, 3).unwrap(), b"234");
        assert!(io.read(1, 8, 3).is_err());
        fs::remove_dir_all(dir).unwrap();
    }
}
