//! Folders as one tar (decision D-5): built on the fly with its size known in
//! advance, so any receiver, a browser included, gets `<folder>.tar`; and
//! unpacked safely by a desktop receiver that asks for it.
//!
//! The archive is POSIX ustar with pax records for paths over 100 bytes or
//! not ASCII (pax is UTF-8 by definition; a bare ustar name is read in the
//! local code page by some tars, Windows' among them), and for sizes past
//! 8 GiB. It carries no times, owners or permissions beyond
//! file/folder: nothing about the sender's machine but names and content.

use std::collections::HashMap;
use std::fs::{self, File, OpenOptions};
use std::io::{self, BufReader, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};

use crate::names;

pub const BLOCK: u64 = 512;
/// Most entries in a folder sent or unpacked.
pub const MAX_ENTRIES: usize = 100_000;
/// Deepest nesting sent or unpacked.
pub const MAX_DEPTH: usize = 64;
/// Longest path inside an archive, in bytes.
pub const MAX_PATH_BYTES: usize = 4096;
/// Largest pax or long-name record read while unpacking.
const MAX_EXTENDED_HEADER: u64 = 64 * 1024;
/// The largest size an ustar header holds (11 octal digits).
const USTAR_MAX_SIZE: u64 = 0o77_777_777_777;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Kind {
    Dir,
    File,
}

struct Entry {
    kind: Kind,
    /// The path in the archive: `top/sub/name` (folders end with `/`).
    name: String,
    /// The path on this machine.
    path: PathBuf,
    size: u64,
    /// Where its first header starts in the archive.
    start: u64,
    /// What the file was when listed: checked when it is opened and at its last byte.
    seen: Seen,
}

/// A listed file's modification time and, on Unix, its identity, so a file
/// edited in place or swapped (for a link to something outside the folder,
/// or through a parent folder replaced by one) is noticed while it is sent.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
struct Seen {
    modified: Option<std::time::SystemTime>,
    /// (device, inode)
    id: Option<(u64, u64)>,
}

impl Seen {
    fn of(meta: &fs::Metadata) -> Self {
        #[cfg(unix)]
        let id = {
            use std::os::unix::fs::MetadataExt;
            Some((meta.dev(), meta.ino()))
        };
        #[cfg(not(unix))]
        let id = None;
        Self {
            modified: meta.modified().ok(),
            id,
        }
    }
}

impl Entry {
    fn pax(&self) -> Vec<u8> {
        let mut out = Vec::new();
        if self.name.len() > 100 || !self.name.is_ascii() {
            pax_record(&mut out, "path", &self.name);
        }
        if self.size > USTAR_MAX_SIZE {
            pax_record(&mut out, "size", &self.size.to_string());
        }
        out
    }

    /// Its headers: a pax header and its records when needed, then the ustar header.
    fn headers(&self) -> Vec<u8> {
        let pax = self.pax();
        let mut out = Vec::with_capacity(3 * BLOCK as usize);
        if !pax.is_empty() {
            out.extend_from_slice(&ustar_header("././@PaxHeader", b'x', pax.len() as u64));
            out.extend_from_slice(&pax);
            out.resize(padded(out.len() as u64) as usize, 0);
        }
        let flag = if self.kind == Kind::Dir { b'5' } else { b'0' };
        out.extend_from_slice(&ustar_header(&self.name, flag, self.size));
        out
    }

    fn header_len(&self) -> u64 {
        let pax = self.pax().len() as u64;
        BLOCK + if pax == 0 { 0 } else { BLOCK + padded(pax) }
    }

    fn end(&self) -> u64 {
        self.start + self.header_len() + padded(self.size)
    }
}

fn padded(n: u64) -> u64 {
    n.div_ceil(BLOCK) * BLOCK
}

/// `"<len> key=value\n"`, where len counts the whole record.
fn pax_record(out: &mut Vec<u8>, key: &str, value: &str) {
    let base = key.len() + value.len() + 3;
    let mut len = base + 1;
    while len != base + len.to_string().len() {
        len = base + len.to_string().len();
    }
    out.extend_from_slice(format!("{len} {key}={value}\n").as_bytes());
}

fn octal(field: &mut [u8], value: u64) {
    let digits = field.len() - 1;
    let text = format!("{value:0digits$o}");
    field[..digits].copy_from_slice(&text.as_bytes()[text.len() - digits..]);
    field[digits] = 0;
}

fn ustar_header(name: &str, flag: u8, size: u64) -> [u8; BLOCK as usize] {
    let mut h = [0u8; BLOCK as usize];
    // A longer name is in the pax record; this is the fallback for old readers.
    let mut cut = name.len().min(100);
    while !name.is_char_boundary(cut) {
        cut -= 1;
    }
    h[..cut].copy_from_slice(&name.as_bytes()[..cut]);
    octal(&mut h[100..108], if flag == b'5' { 0o755 } else { 0o644 });
    octal(&mut h[108..116], 0);
    octal(&mut h[116..124], 0);
    octal(&mut h[124..136], size.min(USTAR_MAX_SIZE));
    octal(&mut h[136..148], 0);
    h[156] = flag;
    h[257..263].copy_from_slice(b"ustar\0");
    h[263..265].copy_from_slice(b"00");
    octal(&mut h[329..337], 0);
    octal(&mut h[337..345], 0);
    h[148..156].fill(b' ');
    let sum: u64 = h.iter().map(|&b| u64::from(b)).sum();
    let text = format!("{sum:06o}");
    h[148..154].copy_from_slice(text.as_bytes());
    h[154] = 0;
    h[155] = b' ';
    h
}

/// The names a folder's children get in the archive, in order. A `\\` is a
/// separator to Windows and to the receiver, so it is never inside a name
/// (where it could also form `..`): it becomes `_`. A name that changes that
/// way (or that is not valid UTF-8) could then equal a sibling's, and two
/// entries with one path would overwrite or merge on extraction: names that
/// need no change keep them, and a changed one takes the first free
/// `name (2)`, `name (3)`...
fn archive_names(children: &[fs::DirEntry]) -> io::Result<Vec<String>> {
    let raw: Vec<_> = children.iter().map(fs::DirEntry::file_name).collect();
    let mut used = std::collections::HashSet::with_capacity(raw.len());
    for name in &raw {
        if let Some(n) = name.to_str().filter(|n| !n.contains('\\')) {
            used.insert(n.to_owned());
        }
    }
    let mut out = Vec::with_capacity(raw.len());
    for name in &raw {
        match name.to_str().filter(|n| !n.contains('\\')) {
            Some(n) => out.push(n.to_owned()),
            None => {
                let wanted = name.to_string_lossy().replace('\\', "_");
                let free = crate::names::candidates(&wanted)
                    .find(|c| !used.contains(c))
                    .ok_or_else(|| io::Error::other("too many names alike in a folder"))?;
                used.insert(free.clone());
                out.push(free);
            }
        }
    }
    Ok(out)
}

/// A folder as a tar archive, read at any offset while it is sent.
pub struct TarSource {
    entries: Vec<Entry>,
    size: u64,
    /// Things in the folder that are not files or folders (links, devices): not sent.
    pub skipped: u64,
    /// The open file being read, by entry index.
    open: Option<(usize, File)>,
}

impl std::fmt::Debug for TarSource {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "TarSource({} entries, {} bytes)",
            self.entries.len(),
            self.size
        )
    }
}

impl TarSource {
    /// Lists `root` (not following links) and lays the archive out. Fails past
    /// [`MAX_ENTRIES`], [`MAX_DEPTH`] or [`MAX_PATH_BYTES`].
    pub fn scan(root: &Path) -> io::Result<Self> {
        // Cleaned as a receiver cleans a name: a top folder called `..\\x` or
        // `C:x` must not read as a parent or a drive in the archive.
        let top = root
            .file_name()
            .map(|n| crate::names::safe_component(&n.to_string_lossy()))
            .unwrap_or_else(|| "folder".to_owned());
        let mut entries = Vec::new();
        let mut skipped = 0;
        // (path on disk, name in archive, depth)
        let mut stack = vec![(root.to_owned(), format!("{top}/"), 1usize)];
        while let Some((dir, prefix, depth)) = stack.pop() {
            push(
                &mut entries,
                Kind::Dir,
                prefix.clone(),
                dir.clone(),
                0,
                Seen::default(),
            )?;
            // Counted as they are listed: a folder with millions of children
            // is refused before they are all held in memory.
            let mut children = Vec::new();
            for child in fs::read_dir(&dir)? {
                if entries.len() + stack.len() + children.len() + skipped as usize >= MAX_ENTRIES {
                    return Err(io::Error::other("the folder holds too many files"));
                }
                children.push(child?);
            }
            children.sort_by_key(|e| e.file_name());
            let parts = archive_names(&children)?;
            let mut dirs = Vec::new();
            for (child, part) in children.into_iter().zip(parts) {
                let meta = fs::symlink_metadata(child.path())?;
                let name = format!("{prefix}{part}");
                if meta.is_dir() {
                    if depth + 1 > MAX_DEPTH {
                        return Err(io::Error::other("the folder is nested too deeply"));
                    }
                    dirs.push((child.path(), format!("{name}/"), depth + 1));
                } else if meta.is_file() {
                    // As the receiver counts it: the folders and the file's name.
                    if depth + 1 > MAX_DEPTH {
                        return Err(io::Error::other("the folder is nested too deeply"));
                    }
                    push(
                        &mut entries,
                        Kind::File,
                        name,
                        child.path(),
                        meta.len(),
                        Seen::of(&meta),
                    )?;
                } else {
                    skipped += 1;
                }
            }
            // Popped in name order.
            stack.extend(dirs.into_iter().rev());
        }
        let mut offset = 0;
        for e in &mut entries {
            e.start = offset;
            offset = e.end();
        }
        Ok(Self {
            entries,
            size: offset + 2 * BLOCK,
            skipped,
            open: None,
        })
    }

    pub fn size(&self) -> u64 {
        self.size
    }

    /// Files and folders in the archive, the top folder included.
    pub fn entries(&self) -> usize {
        self.entries.len()
    }

    /// `length` bytes of the archive from `offset`. Fails if a file is
    /// shorter than it was when listed, or has another size once read to its end.
    pub fn read_at(&mut self, offset: u64, length: usize) -> io::Result<Vec<u8>> {
        let end = offset
            .checked_add(length as u64)
            .filter(|&e| e <= self.size)
            .ok_or_else(|| io::Error::from(io::ErrorKind::UnexpectedEof))?;
        let mut out = Vec::with_capacity(length);
        let mut at = offset;
        while at < end {
            let i = self.entries.partition_point(|e| e.start <= at);
            if i == 0 {
                return Err(io::Error::other("bad archive offset"));
            }
            let i = i - 1;
            let entry = &self.entries[i];
            if at >= entry.end() {
                // The two zero blocks that end the archive.
                out.resize(out.len() + (end - at) as usize, 0);
                break;
            }
            let header_len = entry.header_len();
            let data_start = entry.start + header_len;
            let data_end = data_start + entry.size;
            let take_to = if at < data_start {
                let headers = entry.headers();
                let from = (at - entry.start) as usize;
                let to = (end.min(data_start) - entry.start) as usize;
                out.extend_from_slice(&headers[from..to]);
                end.min(data_start)
            } else if at < data_end {
                let to = end.min(data_end);
                self.read_file(i, at - data_start, (to - at) as usize, &mut out)?;
                to
            } else {
                let to = end.min(entry.end());
                out.resize(out.len() + (to - at) as usize, 0);
                to
            };
            at = take_to;
        }
        Ok(out)
    }

    fn read_file(
        &mut self,
        i: usize,
        offset: u64,
        length: usize,
        out: &mut Vec<u8>,
    ) -> io::Result<()> {
        if self.open.as_ref().is_none_or(|(open, _)| *open != i) {
            let file = File::open(&self.entries[i].path)?;
            // Not the file that was listed (replaced, or reached through a link now).
            if Seen::of(&file.metadata()?).id != self.entries[i].seen.id {
                return Err(changed(io::ErrorKind::InvalidData.into()));
            }
            self.open = Some((i, file));
        }
        let Some((_, file)) = self.open.as_mut() else {
            return Err(io::Error::other("no open file"));
        };
        file.seek(SeekFrom::Start(offset))?;
        let from = out.len();
        out.resize(from + length, 0);
        file.read_exact(&mut out[from..]).map_err(changed)?;
        let size = self.entries[i].size;
        if offset + length as u64 == size {
            let meta = file.metadata()?;
            if meta.len() != size || Seen::of(&meta) != self.entries[i].seen {
                return Err(changed(io::ErrorKind::InvalidData.into()));
            }
        }
        Ok(())
    }
}

fn changed(e: io::Error) -> io::Error {
    io::Error::new(e.kind(), "a file changed while it was sent")
}

fn push(
    entries: &mut Vec<Entry>,
    kind: Kind,
    name: String,
    path: PathBuf,
    size: u64,
    seen: Seen,
) -> io::Result<()> {
    if entries.len() >= MAX_ENTRIES {
        return Err(io::Error::other("the folder holds too many files"));
    }
    if name.len() > MAX_PATH_BYTES {
        return Err(io::Error::other("a path in the folder is too long"));
    }
    entries.push(Entry {
        kind,
        name,
        path,
        size,
        start: 0,
        seen,
    });
    Ok(())
}

/// What [`extract`] made.
pub struct Extracted {
    /// The new folder.
    pub path: PathBuf,
    pub files: u64,
    pub bytes: u64,
}

impl std::fmt::Debug for Extracted {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Extracted({} files, {} bytes)", self.files, self.bytes)
    }
}

/// Unpacks the archive at `archive` into a new folder in `dest`, named after
/// the archive's single top folder (or the archive itself), never replacing
/// anything. Only files and folders are made: an absolute path, a `..`, a
/// link, a device or anything else refuses the whole archive, as do more
/// than [`MAX_ENTRIES`] entries, [`MAX_DEPTH`] levels or more content than the
/// archive's own size. On failure nothing is left in `dest`.
pub fn extract(archive: &Path, dest: &Path) -> io::Result<Extracted> {
    let staging = dest.join(names::temp_name(".dir")?);
    fs::create_dir(&staging)?;
    let result = unpack(archive, &staging).and_then(|(files, bytes)| {
        let fallback = names::safe_file_name(
            names::split_extension(
                &archive
                    .file_name()
                    .map(|n| n.to_string_lossy().into_owned())
                    .unwrap_or_default(),
            )
            .0,
        );
        let mut inside = fs::read_dir(&staging)?.collect::<Result<Vec<_>, _>>()?;
        let path = match inside.as_mut_slice() {
            [only] if only.file_type()?.is_dir() => {
                let name = only.file_name().to_string_lossy().into_owned();
                let path = names::move_dir_to_free_name(&only.path(), dest, &name)?;
                fs::remove_dir(&staging)?;
                path
            }
            _ => names::move_dir_to_free_name(&staging, dest, &fallback)?,
        };
        Ok(Extracted { path, files, bytes })
    });
    if result.is_err() {
        let _ = fs::remove_dir_all(&staging);
    }
    result
}

fn refuse(why: &str) -> io::Error {
    io::Error::new(
        io::ErrorKind::InvalidData,
        format!("refused archive: {why}"),
    )
}

fn unpack(archive: &Path, staging: &Path) -> io::Result<(u64, u64)> {
    let file = File::open(archive)?;
    let limit = file.metadata()?.len();
    let mut r = BufReader::new(file);
    let (mut files, mut bytes, mut entries) = (0u64, 0u64, 0usize);
    let mut folders = Folders::default();
    let mut long_path: Option<String> = None;
    let mut long_size: Option<u64> = None;
    let mut block = [0u8; BLOCK as usize];
    loop {
        r.read_exact(&mut block)?;
        if block.iter().all(|&b| b == 0) {
            break;
        }
        verify_checksum(&block)?;
        let flag = block[156];
        let size = match long_size.take() {
            Some(s) => s,
            None => parse_size(&block[124..136])?,
        };
        match flag {
            b'x' | b'g' | b'L' => {
                if size > MAX_EXTENDED_HEADER {
                    return Err(refuse("oversized extended header"));
                }
                let mut data = vec![0u8; size as usize];
                r.read_exact(&mut data)?;
                skip(&mut r, padded(size) - size)?;
                if flag == b'g' {
                    // A global path or size would apply to every entry after it.
                    if parse_pax(&data)?
                        .iter()
                        .any(|(k, _)| k == "path" || k == "size")
                    {
                        return Err(refuse("global path or size"));
                    }
                } else if flag == b'x' {
                    for (key, value) in parse_pax(&data)? {
                        match key.as_str() {
                            "path" => long_path = Some(value),
                            "size" => {
                                long_size = Some(value.parse().map_err(|_| refuse("bad pax size"))?)
                            }
                            _ => {}
                        }
                    }
                } else if flag == b'L' {
                    let end = data.iter().position(|&b| b == 0).unwrap_or(data.len());
                    long_path = Some(
                        String::from_utf8(data[..end].to_vec())
                            .map_err(|_| refuse("bad long name"))?,
                    );
                }
                continue;
            }
            b'0' | 0 | b'5' => {}
            b'1' | b'2' | b'K' => return Err(refuse("links are not unpacked")),
            b'3' | b'4' | b'6' => return Err(refuse("devices are not unpacked")),
            _ => return Err(refuse("unknown entry type")),
        }
        entries += 1;
        if entries > MAX_ENTRIES {
            return Err(refuse("too many entries"));
        }
        let name = match long_path.take() {
            Some(p) => p,
            None => ustar_name(&block)?,
        };
        let parts = checked_parts(&name)?;
        let is_dir = flag == b'5' || (name.ends_with('/') && size == 0);
        if is_dir {
            if size != 0 {
                return Err(refuse("a folder with content"));
            }
            folders.path(staging, &parts)?;
            continue;
        }
        let Some((file_name, parents)) = parts.split_last() else {
            return Err(refuse("a file with no name"));
        };
        bytes = bytes
            .checked_add(size)
            .filter(|&b| b <= limit)
            .ok_or_else(|| refuse("more content than the archive holds"))?;
        let parent = folders.path(staging, parents)?;
        let path = names::reserve_file(&parent, &names::safe_component(file_name))?;
        let mut out = OpenOptions::new().write(true).open(&path)?;
        let copied = io::copy(&mut (&mut r).take(size), &mut out)?;
        if copied != size {
            return Err(io::ErrorKind::UnexpectedEof.into());
        }
        out.flush()?;
        skip(&mut r, padded(size) - size)?;
        files += 1;
    }
    Ok((files, bytes))
}

/// Most bytes of folder names [`Folders`] keeps while unpacking.
const MAX_FOLDER_NAME_BYTES: usize = 16 * 1024 * 1024;

/// Where each folder of an archive went. Names are made safe one part at a
/// time, and two folders whose safe names are the same (`a?` and `a*` are
/// both `a_`; `A` and `a` on a disk that ignores case) get two folders,
/// `a_` and `a_ (2)`, instead of one with both contents.
#[derive(Default)]
struct Folders {
    /// (parent's index + 1, or 0 for the top; the name in the archive) → index.
    ids: HashMap<(usize, String), usize>,
    /// The name each folder was given on disk.
    names: Vec<String>,
    name_bytes: usize,
}

impl Folders {
    /// The folder on disk for `parts` (names as in the archive), made if new.
    fn path(&mut self, staging: &Path, parts: &[String]) -> io::Result<PathBuf> {
        let mut parent = 0;
        let mut path = staging.to_owned();
        for part in parts {
            let key = (parent, part.clone());
            if let Some(&id) = self.ids.get(&key) {
                path.push(&self.names[id]);
                parent = id + 1;
                continue;
            }
            self.name_bytes += part.len() * 2;
            if self.names.len() >= MAX_ENTRIES || self.name_bytes > MAX_FOLDER_NAME_BYTES {
                return Err(refuse("too many folders"));
            }
            let safe = names::safe_component(part);
            let mut made = None;
            for candidate in names::candidates(&safe) {
                match fs::create_dir(path.join(&candidate)) {
                    Ok(()) => {
                        made = Some(candidate);
                        break;
                    }
                    // Another folder or a file of this archive has the name.
                    Err(e) if e.kind() == io::ErrorKind::AlreadyExists => continue,
                    Err(e) => return Err(e),
                }
            }
            let name = made.ok_or_else(|| refuse("no free folder name"))?;
            path.push(&name);
            self.names.push(name);
            let id = self.names.len() - 1;
            self.ids.insert(key, id);
            parent = id + 1;
        }
        Ok(path)
    }
}

fn skip(r: &mut impl Read, n: u64) -> io::Result<()> {
    let copied = io::copy(&mut r.take(n), &mut io::sink())?;
    if copied == n {
        Ok(())
    } else {
        Err(io::ErrorKind::UnexpectedEof.into())
    }
}

/// The components of an archive path, each made safe; refuses absolute
/// paths, drive letters, `..`, and paths too long or too deep.
/// The parts of a path in an archive, as they are there: refused if absolute,
/// a drive path, with `..`, too long or too deep. [`Folders`] and
/// [`names::safe_component`] make each part safe.
fn checked_parts(name: &str) -> io::Result<Vec<String>> {
    if name.len() > MAX_PATH_BYTES {
        return Err(refuse("path too long"));
    }
    if name.starts_with('/') || name.starts_with('\\') {
        return Err(refuse("absolute path"));
    }
    let bytes = name.as_bytes();
    if bytes.len() >= 2 && bytes[1] == b':' && bytes[0].is_ascii_alphabetic() {
        return Err(refuse("drive path"));
    }
    let mut parts = Vec::new();
    for part in name.split(['/', '\\']) {
        match part {
            "" | "." => continue,
            ".." => return Err(refuse("parent path")),
            p => parts.push(p.to_owned()),
        }
    }
    if parts.len() > MAX_DEPTH {
        return Err(refuse("too deep"));
    }
    Ok(parts)
}

fn verify_checksum(h: &[u8; BLOCK as usize]) -> io::Result<()> {
    let stored = parse_octal(&h[148..156]).ok_or_else(|| refuse("bad checksum field"))?;
    let sum: u64 = h
        .iter()
        .enumerate()
        .map(|(i, &b)| {
            if (148..156).contains(&i) {
                32
            } else {
                u64::from(b)
            }
        })
        .sum();
    if sum == stored {
        Ok(())
    } else {
        Err(refuse("bad checksum"))
    }
}

fn parse_octal(field: &[u8]) -> Option<u64> {
    let text = std::str::from_utf8(field).ok()?;
    let text = text.trim_matches(|c: char| c == '\0' || c == ' ');
    if text.is_empty() {
        return Some(0);
    }
    u64::from_str_radix(text, 8).ok()
}

/// Octal, or GNU base-256 (high bit set) for large sizes.
fn parse_size(field: &[u8]) -> io::Result<u64> {
    if field[0] & 0x80 != 0 {
        if field[0] & 0x40 != 0 {
            return Err(refuse("negative size"));
        }
        let mut v: u64 = u64::from(field[0] & 0x3f);
        for &b in &field[1..] {
            v = v
                .checked_mul(256)
                .and_then(|v| v.checked_add(u64::from(b)))
                .ok_or_else(|| refuse("size overflow"))?;
        }
        return Ok(v);
    }
    parse_octal(field).ok_or_else(|| refuse("bad size"))
}

fn ustar_name(h: &[u8; BLOCK as usize]) -> io::Result<String> {
    let field = |r: std::ops::Range<usize>| {
        let f = &h[r];
        let end = f.iter().position(|&b| b == 0).unwrap_or(f.len());
        String::from_utf8(f[..end].to_vec()).map_err(|_| refuse("name is not UTF-8"))
    };
    let name = field(0..100)?;
    let prefix = if &h[257..262] == b"ustar" {
        field(345..500)?
    } else {
        String::new()
    };
    Ok(if prefix.is_empty() {
        name
    } else {
        format!("{prefix}/{name}")
    })
}

fn parse_pax(data: &[u8]) -> io::Result<Vec<(String, String)>> {
    let mut out = Vec::new();
    let mut rest = data;
    while !rest.is_empty() {
        let space = rest
            .iter()
            .position(|&b| b == b' ')
            .ok_or_else(|| refuse("bad pax record"))?;
        let len: usize = std::str::from_utf8(&rest[..space])
            .ok()
            .and_then(|s| s.parse().ok())
            .filter(|&l| l > space + 1 && l <= rest.len())
            .ok_or_else(|| refuse("bad pax length"))?;
        let record = &rest[space + 1..len];
        let record = record
            .strip_suffix(b"\n")
            .ok_or_else(|| refuse("bad pax record"))?;
        let eq = record
            .iter()
            .position(|&b| b == b'=')
            .ok_or_else(|| refuse("bad pax record"))?;
        let text = |b: &[u8]| String::from_utf8(b.to_vec()).map_err(|_| refuse("pax is not UTF-8"));
        out.push((text(&record[..eq])?, text(&record[eq + 1..])?));
        rest = &rest[len..];
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tree(dir: &Path) -> Vec<(String, Option<Vec<u8>>)> {
        let mut out = Vec::new();
        let mut stack = vec![(dir.to_owned(), String::new())];
        while let Some((d, prefix)) = stack.pop() {
            for e in fs::read_dir(&d).unwrap() {
                let e = e.unwrap();
                let name = format!("{prefix}{}", e.file_name().to_string_lossy());
                if e.file_type().unwrap().is_dir() {
                    out.push((format!("{name}/"), None));
                    stack.push((e.path(), format!("{name}/")));
                } else {
                    out.push((name, Some(fs::read(e.path()).unwrap())));
                }
            }
        }
        out.sort();
        out
    }

    fn sample(dir: &Path) -> PathBuf {
        let root = dir.join("photos");
        let deep = root.join("a").join("b");
        fs::create_dir_all(&deep).unwrap();
        fs::create_dir(root.join("empty")).unwrap();
        fs::write(root.join("x.txt"), b"hello").unwrap();
        fs::write(root.join(".hidden"), b"").unwrap();
        fs::write(deep.join("é ü.bin"), vec![9u8; 70_000]).unwrap();
        let long = "n".repeat(150);
        fs::write(root.join("a").join(&long), b"long name").unwrap();
        root
    }

    fn whole(src: &mut TarSource) -> Vec<u8> {
        src.read_at(0, src.size() as usize).unwrap()
    }

    #[test]
    fn a_folder_round_trips_and_reads_match_at_any_offset() {
        let dir = crate::test_dir();
        let root = sample(&dir);
        let mut src = TarSource::scan(&root).unwrap();
        assert_eq!(src.size() % BLOCK, 0);
        let all = whole(&mut src);
        assert_eq!(all.len() as u64, src.size());
        // Chunked reads in the protocol's size, and odd ones, give the same bytes.
        for step in [16_000usize, 7, 511, 513, 100_003] {
            let mut joined = Vec::new();
            let mut at = 0u64;
            while at < src.size() {
                let n = step.min((src.size() - at) as usize);
                joined.extend(src.read_at(at, n).unwrap());
                at += n as u64;
            }
            assert!(joined == all, "step {step}");
        }
        assert!(src.read_at(src.size() - 1, 2).is_err());

        let archive = dir.join("photos.tar");
        fs::write(&archive, &all).unwrap();
        let out = dir.join("out");
        fs::create_dir(&out).unwrap();
        let got = extract(&archive, &out).unwrap();
        assert_eq!(got.path, out.join("photos"));
        assert_eq!(got.files, 4);
        assert_eq!(tree(&got.path), tree(&root));
        // A second unpack never replaces the first.
        let again = extract(&archive, &out).unwrap();
        assert_eq!(again.path, out.join("photos (2)"));
        assert_eq!(fs::read_dir(&out).unwrap().count(), 2);
        fs::remove_dir_all(dir).unwrap();
    }

    /// The system's tar reads what we build (the format a browser user gets).
    #[test]
    fn system_tar_reads_the_archive() {
        let Ok(probe) = std::process::Command::new("tar").arg("--version").output() else {
            return; // No tar on this machine: the round trip above still ran.
        };
        assert!(probe.status.success());
        // A plain path: Windows' tar may not take the `\\?\` form.
        let dir = std::env::temp_dir().join(names::temp_name("-systar").unwrap());
        fs::create_dir(&dir).unwrap();
        let root = sample(&dir);
        let mut src = TarSource::scan(&root).unwrap();
        let archive = dir.join("photos.tar");
        fs::write(&archive, whole(&mut src)).unwrap();
        let out = dir.join("sys");
        fs::create_dir(&out).unwrap();
        let status = std::process::Command::new("tar")
            .arg("-xf")
            .arg(&archive)
            .arg("-C")
            .arg(&out)
            .status()
            .unwrap();
        assert!(status.success());
        assert_eq!(tree(&out.join("photos")), tree(&root));
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn a_file_that_changes_while_sent_fails_the_read() {
        let dir = crate::test_dir();
        let root = dir.join("f");
        fs::create_dir(&root).unwrap();
        fs::write(root.join("grow"), b"1234").unwrap();
        let mut src = TarSource::scan(&root).unwrap();
        fs::write(root.join("grow"), b"123456").unwrap();
        assert!(src.read_at(0, src.size() as usize).is_err());
        fs::write(root.join("grow"), b"12").unwrap();
        let mut src2 = TarSource::scan(&root).unwrap();
        fs::write(root.join("grow"), b"1").unwrap();
        assert!(src2.read_at(0, src2.size() as usize).is_err());
        fs::remove_dir_all(dir).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn links_in_a_sent_folder_are_skipped() {
        let dir = crate::test_dir();
        let root = dir.join("f");
        fs::create_dir(&root).unwrap();
        fs::write(root.join("real"), b"x").unwrap();
        std::os::unix::fs::symlink("/etc/passwd", root.join("link")).unwrap();
        let src = TarSource::scan(&root).unwrap();
        assert_eq!((src.entries(), src.skipped), (2, 1));
        fs::remove_dir_all(dir).unwrap();
    }

    /// Builds an archive from raw entries: (name, type flag, content, pax records).
    /// (name, type flag, content, pax records).
    type RawEntry<'a> = (&'a str, u8, &'a [u8], &'a [(&'a str, &'a str)]);

    fn hostile(entries: &[RawEntry<'_>]) -> Vec<u8> {
        let mut out = Vec::new();
        for (name, flag, data, pax) in entries {
            if !pax.is_empty() {
                let mut records = Vec::new();
                for (k, v) in *pax {
                    pax_record(&mut records, k, v);
                }
                out.extend_from_slice(&ustar_header("x", b'x', records.len() as u64));
                out.extend_from_slice(&records);
                out.resize(padded(out.len() as u64) as usize, 0);
            }
            let mut h = ustar_header(name, *flag, data.len() as u64);
            if *flag == b'2' || *flag == b'1' {
                h[157..168].copy_from_slice(b"/etc/passwd");
                h[148..156].fill(b' ');
                let sum: u64 = h.iter().map(|&b| u64::from(b)).sum();
                h[148..154].copy_from_slice(format!("{sum:06o}").as_bytes());
                h[154] = 0;
            }
            out.extend_from_slice(&h);
            out.extend_from_slice(data);
            out.resize(padded(out.len() as u64) as usize, 0);
        }
        out.resize(out.len() + 1024, 0);
        out
    }

    #[test]
    fn hostile_archives_are_refused_and_leave_nothing() {
        let dir = crate::test_dir();
        let out = dir.join("out");
        fs::create_dir(&out).unwrap();
        let cases: Vec<(&str, Vec<u8>)> = vec![
            ("dotdot", hostile(&[("../evil", b'0', b"x", &[])])),
            (
                "nested dotdot",
                hostile(&[("a/../../evil", b'0', b"x", &[])]),
            ),
            ("absolute", hostile(&[("/tmp/evil", b'0', b"x", &[])])),
            ("backslash", hostile(&[("\\evil", b'0', b"x", &[])])),
            (
                "backslash dotdot",
                hostile(&[("a\\..\\..\\evil", b'0', b"x", &[])]),
            ),
            ("drive", hostile(&[("C:evil", b'0', b"x", &[])])),
            ("symlink", hostile(&[("link", b'2', b"", &[])])),
            ("hardlink", hostile(&[("link", b'1', b"", &[])])),
            ("char device", hostile(&[("dev", b'3', b"", &[])])),
            ("fifo", hostile(&[("fifo", b'6', b"", &[])])),
            (
                "pax dotdot",
                hostile(&[("ok", b'0', b"x", &[("path", "../../evil")])]),
            ),
            (
                "pax absolute",
                hostile(&[("ok", b'0', b"x", &[("path", "/etc/evil")])]),
            ),
            (
                "pax huge size",
                hostile(&[("ok", b'0', b"x", &[("size", "99999999999")])]),
            ),
            ("unknown type", hostile(&[("ok", b'Z', b"", &[])])),
        ];
        for (what, bytes) in cases {
            let archive = dir.join("in.tar");
            fs::write(&archive, &bytes).unwrap();
            assert!(extract(&archive, &out).is_err(), "{what}");
            assert_eq!(fs::read_dir(&out).unwrap().count(), 0, "{what}");
        }
        assert!(!dir.join("evil").exists());

        let mut corrupt = hostile(&[("ok", b'0', b"x", &[])]);
        corrupt[0] = b'p';
        fs::write(dir.join("c.tar"), &corrupt).unwrap();
        assert!(extract(&dir.join("c.tar"), &out).is_err());

        let deep = vec!["d"; MAX_DEPTH + 1].join("/") + "/f";
        fs::write(
            dir.join("d.tar"),
            hostile(&[("ok", b'0', b"x", &[("path", &deep)])]),
        )
        .unwrap();
        assert!(extract(&dir.join("d.tar"), &out).is_err());
        assert_eq!(fs::read_dir(&out).unwrap().count(), 0);
        fs::remove_dir_all(dir).unwrap();
    }

    /// A global pax header may not set a path or size for the entries after it.
    #[test]
    fn a_global_path_is_refused() {
        let dir = crate::test_dir();
        let out = dir.join("out");
        fs::create_dir(&out).unwrap();
        let mut records = Vec::new();
        pax_record(&mut records, "path", "elsewhere");
        let mut bytes = ustar_header("g", b'g', records.len() as u64).to_vec();
        bytes.extend_from_slice(&records);
        bytes.resize(padded(bytes.len() as u64) as usize, 0);
        bytes.extend_from_slice(&hostile(&[("ok", b'0', b"x", &[])]));
        fs::write(dir.join("g.tar"), &bytes).unwrap();
        assert!(extract(&dir.join("g.tar"), &out).is_err());
        assert_eq!(fs::read_dir(&out).unwrap().count(), 0);
        fs::remove_dir_all(dir).unwrap();
    }

    /// The sender refuses what this receiver would refuse: a file below 64 folders.
    #[test]
    fn a_file_nested_past_the_limit_is_not_sent() {
        let dir = crate::test_dir();
        let root = dir.join("top");
        // The top folder and MAX_DEPTH - 2 below it: the file is the 64th part.
        let deepest = (0..MAX_DEPTH - 2).fold(root.clone(), |p, _| p.join("d"));
        fs::create_dir_all(&deepest).unwrap();
        fs::write(deepest.join("f"), b"x").unwrap();
        assert!(TarSource::scan(&root).is_ok());
        fs::create_dir(deepest.join("d")).unwrap();
        fs::write(deepest.join("d").join("f"), b"x").unwrap();
        assert!(TarSource::scan(&root).is_err());
        fs::remove_dir_all(dir).unwrap();
    }

    /// An edit that keeps the size is noticed too (by the modification time).
    #[test]
    fn a_same_size_edit_fails_the_read() {
        let dir = crate::test_dir();
        let root = dir.join("f");
        fs::create_dir(&root).unwrap();
        let file = root.join("same");
        fs::write(&file, b"abcd").unwrap();
        let then = std::time::SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(1_000_000);
        File::options()
            .write(true)
            .open(&file)
            .unwrap()
            .set_modified(then)
            .unwrap();
        let mut src = TarSource::scan(&root).unwrap();
        fs::write(&file, b"wxyz").unwrap();
        assert!(src.read_at(0, src.size() as usize).is_err());
        fs::remove_dir_all(dir).unwrap();
    }

    /// A Unix name with `\` (even one that reads as `..` on Windows) goes as `_`.
    #[cfg(unix)]
    #[test]
    fn backslashes_in_unix_names_are_not_separators() {
        let dir = crate::test_dir();
        let root = dir.join("top");
        fs::create_dir(&root).unwrap();
        fs::write(root.join("..\\x"), b"1").unwrap();
        let mut src = TarSource::scan(&root).unwrap();
        let archive = dir.join("t.tar");
        fs::write(&archive, whole(&mut src)).unwrap();
        let out = dir.join("out");
        fs::create_dir(&out).unwrap();
        let got = extract(&archive, &out).unwrap();
        let names: Vec<_> = tree(&got.path).into_iter().map(|(n, _)| n).collect();
        assert_eq!(names, [".._x"]);
        fs::remove_dir_all(dir).unwrap();
    }

    /// A name changed for the archive never takes a sibling's name: both
    /// files arrive, and the one that needed no change keeps its name.
    #[cfg(unix)]
    #[test]
    fn a_changed_name_does_not_take_a_siblings() {
        let dir = crate::test_dir();
        let root = dir.join("top");
        fs::create_dir(&root).unwrap();
        fs::write(root.join("a\\b.txt"), b"1").unwrap();
        fs::write(root.join("a_b.txt"), b"2").unwrap();
        let mut src = TarSource::scan(&root).unwrap();
        let archive = dir.join("t.tar");
        fs::write(&archive, whole(&mut src)).unwrap();
        let out = dir.join("out");
        fs::create_dir(&out).unwrap();
        let got = extract(&archive, &out).unwrap();
        assert_eq!(
            tree(&got.path),
            [
                ("a_b (2).txt".to_owned(), Some(b"1".to_vec())),
                ("a_b.txt".to_owned(), Some(b"2".to_vec()))
            ]
        );
        fs::remove_dir_all(dir).unwrap();
    }

    /// The top folder's own name is cleaned too: it cannot read as a parent
    /// or a drive, and the archive extracts.
    #[cfg(unix)]
    #[test]
    fn the_top_name_cannot_read_as_a_path() {
        for top in ["..\\album", "C:album"] {
            let dir = crate::test_dir();
            let root = dir.join(top);
            fs::create_dir(&root).unwrap();
            fs::write(root.join("x"), b"1").unwrap();
            let mut src = TarSource::scan(&root).unwrap();
            let archive = dir.join("t.tar");
            fs::write(&archive, whole(&mut src)).unwrap();
            let out = dir.join("out");
            fs::create_dir(&out).unwrap();
            let got = extract(&archive, &out).unwrap();
            assert_eq!(got.path.parent(), Some(out.as_path()), "{top}");
            assert_eq!(
                tree(&got.path),
                [("x".to_owned(), Some(b"1".to_vec()))],
                "{top}"
            );
            fs::remove_dir_all(dir).unwrap();
        }
    }

    /// A listed file swapped for a link to a file outside the folder is not read.
    #[cfg(unix)]
    #[test]
    fn a_file_swapped_for_a_link_is_not_read() {
        let dir = crate::test_dir();
        let root = dir.join("f");
        fs::create_dir(&root).unwrap();
        fs::write(root.join("a"), b"mine").unwrap();
        fs::write(dir.join("secret"), b"nope").unwrap();
        let mut src = TarSource::scan(&root).unwrap();
        fs::remove_file(root.join("a")).unwrap();
        std::os::unix::fs::symlink(dir.join("secret"), root.join("a")).unwrap();
        assert!(src.read_at(0, src.size() as usize).is_err());
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn hostile_names_inside_are_made_safe() {
        let dir = crate::test_dir();
        let out = dir.join("out");
        fs::create_dir(&out).unwrap();
        let archive = dir.join("odd.tar");
        fs::write(
            &archive,
            hostile(&[
                ("top/", b'5', b"", &[]),
                ("top/CON", b'0', b"1", &[]),
                ("top/name. ", b'0', b"2", &[]),
                ("top/photo\u{202E}gpj.exe", b'0', b"3", &[]),
                ("top/./dup", b'0', b"4", &[]),
                ("top/dup", b'0', b"5", &[]),
            ]),
        )
        .unwrap();
        let got = extract(&archive, &out).unwrap();
        assert_eq!(got.path, out.join("top"));
        let names: Vec<_> = tree(&got.path).into_iter().map(|(n, _)| n).collect();
        assert_eq!(names, ["_CON", "dup", "dup (2)", "name", "photogpj.exe"]);
        fs::remove_dir_all(dir).unwrap();
    }

    /// Folders whose safe names are the same stay two folders.
    #[test]
    fn folders_that_clean_to_one_name_stay_apart() {
        let dir = crate::test_dir();
        let out = dir.join("out");
        fs::create_dir(&out).unwrap();
        let archive = dir.join("same.tar");
        fs::write(
            &archive,
            hostile(&[
                ("top/a?/", b'5', b"", &[]),
                ("top/a?/x", b'0', b"1", &[]),
                ("top/a*/y", b'0', b"2", &[]),
                ("top/a?/z", b'0', b"3", &[]),
            ]),
        )
        .unwrap();
        let got = extract(&archive, &out).unwrap();
        let names: Vec<_> = tree(&got.path).into_iter().map(|(n, _)| n).collect();
        assert_eq!(names, ["a_ (2)/", "a_ (2)/y", "a_/", "a_/x", "a_/z"]);
        fs::remove_dir_all(dir).unwrap();
    }

    /// Past Windows' 260-character limit: the `\\?\` destination carries it.
    #[test]
    fn paths_longer_than_260_characters() {
        let dir = crate::test_dir();
        let deep = format!("top/{}/f.bin", vec!["d".repeat(40); 10].join("/"));
        let archive = dir.join("long.tar");
        fs::write(
            &archive,
            hostile(&[
                ("top/", b'5', b"", &[]),
                ("x", b'0', b"deep", &[("path", &deep)]),
            ]),
        )
        .unwrap();
        let out = dir.join("out");
        fs::create_dir(&out).unwrap();
        let got = extract(&archive, &out).unwrap();
        let file = got.path.join(deep.strip_prefix("top/").unwrap());
        assert!(file.as_os_str().len() > 400);
        assert_eq!(fs::read(&file).unwrap(), b"deep");
        // And back: the folder is listed and read with the same long paths.
        let mut src = TarSource::scan(&got.path).unwrap();
        assert_eq!(src.entries(), 12);
        assert!(src.read_at(0, src.size() as usize).is_ok());
        fs::remove_dir_all(dir).unwrap();
    }

    /// A name that is not ASCII is also in a pax record, which every reader
    /// takes as UTF-8; an ASCII one is not, to keep archives small.
    #[test]
    fn names_that_are_not_ascii_get_a_pax_record() {
        let entry = |name: &str| Entry {
            kind: Kind::File,
            name: name.to_owned(),
            path: PathBuf::new(),
            size: 1,
            start: 0,
            seen: Seen::default(),
        };
        assert!(entry("a/plain.txt").pax().is_empty());
        let pax = entry("a/é ü.bin").pax();
        assert_eq!(
            parse_pax(&pax).unwrap(),
            [("path".to_owned(), "a/é ü.bin".to_owned())]
        );
    }

    #[test]
    fn pax_lengths_count_themselves() {
        for value_len in [0usize, 1, 5, 6, 7, 90, 95, 96, 97, 994, 995, 996] {
            let mut out = Vec::new();
            pax_record(&mut out, "path", &"v".repeat(value_len));
            let parsed = parse_pax(&out).unwrap();
            assert_eq!(parsed[0].1.len(), value_len);
        }
    }

    #[test]
    fn many_files() {
        let dir = crate::test_dir();
        let root = dir.join("many");
        fs::create_dir(&root).unwrap();
        for i in 0..2000 {
            fs::write(root.join(format!("{i:05}")), i.to_string()).unwrap();
        }
        let mut src = TarSource::scan(&root).unwrap();
        assert_eq!(src.entries(), 2001);
        let archive = dir.join("many.tar");
        fs::write(&archive, whole(&mut src)).unwrap();
        let out = dir.join("out");
        fs::create_dir(&out).unwrap();
        assert_eq!(extract(&archive, &out).unwrap().files, 2000);
        fs::remove_dir_all(dir).unwrap();
    }
}
