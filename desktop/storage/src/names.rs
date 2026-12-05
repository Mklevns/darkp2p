//! Names a peer chose, made safe to create on Windows, macOS and Linux, and
//! free names that never replace an existing file.

use std::fs::{self, OpenOptions};
use std::io;
use std::path::{Path, PathBuf};

/// Longest name, in bytes; most file systems allow 255.
pub const MAX_NAME_BYTES: usize = 200;
/// Attempts at a free name (`name (2).ext` ...) before giving up.
pub const MAX_NAME_ATTEMPTS: u32 = 1000;
/// Longest extension kept apart when a name is shortened or numbered.
const MAX_EXTENSION_BYTES: usize = 16;

/// Characters that reorder or hide text: a name such as `photo\u{202E}gpj.exe`
/// would show as `photoexe.jpg`.
fn is_invisible(c: char) -> bool {
    matches!(
        c,
        '\u{200B}'..='\u{200F}'
            | '\u{202A}'..='\u{202E}'
            | '\u{2060}'..='\u{2064}'
            | '\u{2066}'..='\u{2069}'
            | '\u{061C}'
            | '\u{FEFF}'
    )
}

/// A received file's name. No path separators or characters Windows refuses,
/// no control or direction-changing characters, no leading dot (hidden files,
/// `..`), no trailing dot or space, no reserved device name (`CON`, `NUL`,
/// `COM1`...), and at most [`MAX_NAME_BYTES`] bytes with the extension kept.
pub fn safe_file_name(name: &str) -> String {
    clean(name, false)
}

/// One component of a path inside a received folder: as [`safe_file_name`],
/// but a leading dot is kept (`.gitignore`). A name of dots only is refused
/// by the caller before this; here it becomes `file`.
pub fn safe_component(name: &str) -> String {
    clean(name, true)
}

fn clean(name: &str, keep_leading_dot: bool) -> String {
    let mapped: String = name
        .chars()
        .filter(|c| !is_invisible(*c))
        .map(|c| {
            if c.is_control() || matches!(c, '<' | '>' | ':' | '"' | '/' | '\\' | '|' | '?' | '*') {
                '_'
            } else {
                c
            }
        })
        .collect();
    let start =
        mapped.trim_start_matches(|c: char| c.is_whitespace() || (c == '.' && !keep_leading_dot));
    let trimmed = start.trim_end_matches(|c: char| c == '.' || c.is_whitespace());
    let mut out = if trimmed.is_empty() || trimmed.chars().all(|c| c == '.') {
        "file".to_owned()
    } else {
        trimmed.to_owned()
    };
    if out.len() > MAX_NAME_BYTES {
        let (stem, ext) = split_extension(&out);
        let ext = ext.to_owned();
        let mut cut = MAX_NAME_BYTES - ext.len();
        while !stem.is_char_boundary(cut) {
            cut -= 1;
        }
        // The cut may end on a space or dot, which Windows would drop.
        let stem = stem[..cut].trim_end_matches(|c: char| c == '.' || c.is_whitespace());
        let stem = if stem.is_empty() { "file" } else { stem };
        out = format!("{stem}{ext}");
    }
    // After the cut, which can leave a device name (`CON` and spaces, then more).
    if is_reserved(&out) {
        out.insert(0, '_');
    }
    out
}

/// Windows device names, with or without an extension (`nul.txt` is `NUL`).
fn is_reserved(name: &str) -> bool {
    let stem = name
        .split('.')
        .next()
        .unwrap_or("")
        .trim_end()
        .to_ascii_uppercase();
    matches!(
        stem.as_str(),
        "CON" | "PRN" | "AUX" | "NUL" | "CONIN$" | "CONOUT$"
    ) || ((stem.starts_with("COM") || stem.starts_with("LPT"))
        && stem.chars().count() == 4
        && stem
            .chars()
            .nth(3)
            .is_some_and(|c| c.is_ascii_digit() || matches!(c, '¹' | '²' | '³')))
}

/// `("archive.tar", ".gz")` for `archive.tar.gz`; no extension for `.hidden`.
pub fn split_extension(name: &str) -> (&str, &str) {
    match name.rfind('.') {
        Some(i) if i > 0 && name.len() - i <= MAX_EXTENSION_BYTES => (&name[..i], &name[i..]),
        _ => (name, ""),
    }
}

/// `name`, then `name (2)`, `name (3)`... with the extension kept last.
pub fn candidates(name: &str) -> impl Iterator<Item = String> + '_ {
    let (stem, ext) = split_extension(name);
    (1..=MAX_NAME_ATTEMPTS).map(move |n| {
        if n == 1 {
            name.to_owned()
        } else {
            format!("{stem} ({n}){ext}")
        }
    })
}

/// Creates an empty file under the first free candidate name in `dir` and
/// returns its path. The exclusive create is the reservation: nothing that
/// exists is ever opened for writing.
pub fn reserve_file(dir: &Path, name: &str) -> io::Result<PathBuf> {
    for candidate in candidates(name) {
        let path = dir.join(&candidate);
        match OpenOptions::new().write(true).create_new(true).open(&path) {
            Ok(_) => return Ok(path),
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(e),
        }
    }
    Err(io::Error::other("no free file name"))
}

/// Moves the directory `from` to the first free candidate name in `dir`,
/// never over anything another process made.
///
/// * Linux and macOS: the name is reserved by creating an empty directory
///   (exclusive, like a file's `create_new`), then `from` replaces that
///   directory of ours. Should something take its place first, the rename
///   fails (not empty) or replaces an empty directory only.
/// * Windows: a rename never replaces a directory, so it is the reservation.
pub fn move_dir_to_free_name(from: &Path, dir: &Path, name: &str) -> io::Result<PathBuf> {
    for candidate in candidates(name) {
        let path = dir.join(&candidate);
        #[cfg(unix)]
        match fs::create_dir(&path) {
            Ok(()) => {}
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(e),
        }
        #[cfg(not(unix))]
        if fs::symlink_metadata(&path).is_ok() {
            continue;
        }
        match fs::rename(from, &path) {
            Ok(()) => return Ok(path),
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(e) if e.kind() == io::ErrorKind::DirectoryNotEmpty => continue,
            Err(e) => {
                // The reservation, if it is still ours and empty.
                #[cfg(unix)]
                let _ = fs::remove_dir(&path);
                return Err(e);
            }
        }
    }
    Err(io::Error::other("no free folder name"))
}

/// A hidden temporary name in the destination, unguessable and unique.
pub fn temp_name(suffix: &str) -> io::Result<String> {
    let mut random = [0u8; 8];
    getrandom::fill(&mut random).map_err(|e| io::Error::other(e.to_string()))?;
    Ok(format!(".darkp2p-{}{suffix}", crate::hash::to_hex(&random)))
}

/// The destination directory as an absolute path. On Windows this is the
/// `\\?\` form, so paths under it may pass 260 characters.
pub fn destination(dir: &Path) -> io::Result<PathBuf> {
    let dir = fs::canonicalize(dir)?;
    if !dir.is_dir() {
        return Err(io::Error::new(
            io::ErrorKind::NotADirectory,
            "not a directory",
        ));
    }
    Ok(dir)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hostile_names_are_made_safe() {
        for (raw, want) in [
            ("report.pdf", "report.pdf"),
            ("../../etc/passwd", "_.._etc_passwd"),
            ("..", "file"),
            ("...", "file"),
            (".bashrc", "bashrc"),
            ("a\\b/c", "a_b_c"),
            ("C:\\Windows\\x.dll", "C__Windows_x.dll"),
            ("what?.txt", "what_.txt"),
            ("CON", "_CON"),
            ("con.txt", "_con.txt"),
            ("nul", "_nul"),
            ("NUL.tar.gz", "_NUL.tar.gz"),
            ("com1.log", "_com1.log"),
            ("COM¹", "_COM¹"),
            ("COM10", "COM10"),
            ("lpt9", "_lpt9"),
            ("conin$", "_conin$"),
            ("name. ", "name"),
            ("trailing...", "trailing"),
            ("tab\there", "tab_here"),
            ("new\nline", "new_line"),
            ("", "file"),
            ("   ", "file"),
            ("été.txt", "été.txt"),
            ("photo\u{202E}gpj.exe", "photogpj.exe"),
            ("a\u{200B}b\u{2066}c\u{FEFF}", "abc"),
        ] {
            assert_eq!(safe_file_name(raw), want, "{raw:?}");
        }
        // A cut that lands on a space or dot drops it too.
        let spaced = format!("{} {}.txt", "a".repeat(195), "b".repeat(50));
        assert_eq!(safe_file_name(&spaced), format!("{}.txt", "a".repeat(195)));
        // A cut that leaves a device name is caught after it.
        let device = format!("CON{}x", " ".repeat(197));
        assert_eq!(safe_file_name(&device), "_CON");
        let device = format!("nul{}x.txt", " ".repeat(200));
        assert_eq!(safe_file_name(&device), "_nul.txt");
        let dotted = format!("{}..{}", "a".repeat(198), "b".repeat(50));
        assert_eq!(safe_file_name(&dotted), "a".repeat(198));
        let long = format!("{}.tar.gz", "é".repeat(300));
        let safe = safe_file_name(&long);
        assert!(
            safe.len() <= MAX_NAME_BYTES && safe.ends_with(".gz"),
            "{safe}"
        );
    }

    #[test]
    fn components_keep_a_leading_dot() {
        assert_eq!(safe_component(".gitignore"), ".gitignore");
        assert_eq!(safe_component("."), "file");
        assert_eq!(safe_component(".."), "file");
        assert_eq!(safe_component("aux"), "_aux");
    }

    #[test]
    fn numbered_candidates_keep_the_extension() {
        let c: Vec<_> = candidates("a.txt").take(3).collect();
        assert_eq!(c, ["a.txt", "a (2).txt", "a (3).txt"]);
        let c: Vec<_> = candidates(".hidden").take(2).collect();
        assert_eq!(c, [".hidden", ".hidden (2)"]);
    }

    #[test]
    fn reserving_never_reuses_a_name() {
        let dir = crate::test_dir();
        fs::write(dir.join("a.txt"), b"old").unwrap();
        let first = reserve_file(&dir, "a.txt").unwrap();
        let second = reserve_file(&dir, "a.txt").unwrap();
        assert_eq!(first, dir.join("a (2).txt"));
        assert_eq!(second, dir.join("a (3).txt"));
        assert_eq!(fs::read(dir.join("a.txt")).unwrap(), b"old");

        fs::create_dir(dir.join("f")).unwrap();
        fs::write(dir.join("f/keep"), b"x").unwrap();
        let staged = dir.join("staged");
        fs::create_dir(&staged).unwrap();
        let moved = move_dir_to_free_name(&staged, &dir, "f").unwrap();
        assert_eq!(moved, dir.join("f (2)"));
        assert!(dir.join("f/keep").exists());
        fs::remove_dir_all(dir).unwrap();
    }
}
