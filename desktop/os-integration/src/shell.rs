//! "Send with darkp2p" in the file manager, for the current user only. Each
//! entry runs `<app> --send <paths>`, which the running app picks up.
//!
//! * Windows: a classic context-menu verb under
//!   `HKCU\Software\Classes\{*,Directory}\shell`, and a Send To shortcut.
//!   The Windows 11 compact menu needs a packaged extension and is left out:
//!   the verb shows under "Show more options".
//! * Linux: a Nautilus script and a Dolphin service menu. The `.deb` and
//!   `.rpm` install the same entries for every user (Phase D5).

use std::io;
use std::path::{Path, PathBuf};

/// The label in every menu.
pub const LABEL: &str = "Send with darkp2p";
/// The file name of the Nautilus script, which is also its menu label.
pub const NAUTILUS_SCRIPT: &str = "Send with darkp2p";
pub const DOLPHIN_MENU: &str = "darkp2p-send.desktop";
/// The registry key name of the verb.
pub const VERB: &str = "darkp2p.send";

/// A shell word in single quotes: nothing in it is expanded.
fn sh_quote(s: &str) -> String {
    format!("'{}'", s.replace('\'', r"'\''"))
}

/// An argument of a desktop entry's `Exec` key, quoted per the Desktop Entry
/// Specification, then escaped as a string value (`\` doubled).
fn desktop_exec_quote(s: &str) -> String {
    let mut quoted = String::from("\"");
    for c in s.chars() {
        match c {
            '"' | '`' | '$' | '\\' => {
                quoted.push('\\');
                quoted.push(c);
            }
            '%' => quoted.push_str("%%"),
            _ => quoted.push(c),
        }
    }
    quoted.push('"');
    quoted.replace('\\', r"\\")
}

/// The Nautilus script: Nautilus passes the selected local paths as arguments.
pub fn nautilus_script(exe: &Path) -> String {
    format!(
        "#!/bin/sh\n# Added by darkp2p (Settings, \"{LABEL}\" in the file manager).\nexec {} --send \"$@\"\n",
        sh_quote(&exe.to_string_lossy())
    )
}

/// The Dolphin service menu, for files and folders.
pub fn dolphin_menu(exe: &Path) -> String {
    format!(
        "[Desktop Entry]\n\
         Type=Service\n\
         MimeType=all/allfiles;inode/directory;\n\
         X-KDE-ServiceTypes=KonqPopupMenu/Plugin\n\
         Actions=darkp2pSend;\n\
         \n\
         [Desktop Action darkp2pSend]\n\
         Name={LABEL}\n\
         Icon=darkp2p\n\
         Exec={} --send %F\n",
        desktop_exec_quote(&exe.to_string_lossy())
    )
}

/// The verb's command line. Explorer runs it once per selected item; the
/// running app gathers them into one batch.
pub fn windows_command(exe: &Path) -> String {
    format!("\"{}\" --send \"%1\"", exe.display())
}

/// Where the Linux entries go under `data_home` (`$XDG_DATA_HOME`, or `~/.local/share`).
pub fn linux_paths(data_home: &Path) -> [PathBuf; 2] {
    [
        data_home.join("nautilus/scripts").join(NAUTILUS_SCRIPT),
        data_home.join("kio/servicemenus").join(DOLPHIN_MENU),
    ]
}

/// `$XDG_DATA_HOME` if absolute, else `$HOME/.local/share`.
pub fn data_home() -> Option<PathBuf> {
    if let Some(d) = std::env::var_os("XDG_DATA_HOME").map(PathBuf::from)
        && d.is_absolute()
    {
        return Some(d);
    }
    let home = PathBuf::from(std::env::var_os("HOME")?);
    home.is_absolute().then(|| home.join(".local/share"))
}

/// Writes both Linux entries, executable (Dolphin requires it for a service menu).
pub fn install_linux(data_home: &Path, exe: &Path) -> io::Result<()> {
    let [script, menu] = linux_paths(data_home);
    write_executable(&script, &nautilus_script(exe))?;
    write_executable(&menu, &dolphin_menu(exe))
}

/// Removes them; what is already gone is fine.
pub fn uninstall_linux(data_home: &Path) -> io::Result<()> {
    for path in linux_paths(data_home) {
        match std::fs::remove_file(&path) {
            Ok(()) => {}
            Err(e) if e.kind() == io::ErrorKind::NotFound => {}
            Err(e) => return Err(e),
        }
    }
    Ok(())
}

pub fn installed_linux(data_home: &Path) -> bool {
    linux_paths(data_home).iter().all(|p| p.is_file())
}

fn write_executable(path: &Path, content: &str) -> io::Result<()> {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    // Written beside, then renamed: a half-written script never runs.
    let tmp = path.with_extension("darkp2p-tmp");
    std::fs::write(&tmp, content)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(0o755))?;
    }
    std::fs::rename(&tmp, path).inspect_err(|_| {
        let _ = std::fs::remove_file(&tmp);
    })
}

/// The registry keys under `HKCU\Software\Classes` that carry the verb.
pub const WINDOWS_CLASSES: [&str; 2] = ["*", "Directory"];

#[cfg(windows)]
mod windows {
    use super::*;
    use winreg::RegKey;
    use winreg::enums::HKEY_CURRENT_USER;

    fn send_to() -> io::Result<PathBuf> {
        let appdata = std::env::var_os("APPDATA")
            .map(PathBuf::from)
            .ok_or_else(|| io::Error::other("APPDATA is not set"))?;
        Ok(appdata.join(r"Microsoft\Windows\SendTo\darkp2p.lnk"))
    }

    fn verb_key(class: &str) -> String {
        format!(r"Software\Classes\{class}\shell\{VERB}")
    }

    pub fn install(exe: &Path) -> io::Result<()> {
        let hkcu = RegKey::predef(HKEY_CURRENT_USER);
        for class in WINDOWS_CLASSES {
            let (verb, _) = hkcu.create_subkey(verb_key(class))?;
            verb.set_value("", &LABEL)?;
            verb.set_value("Icon", &format!("\"{}\",0", exe.display()))?;
            let (command, _) = verb.create_subkey("command")?;
            command.set_value("", &windows_command(exe))?;
        }
        let mut link = mslnk::ShellLink::new(exe).map_err(io::Error::other)?;
        link.set_arguments(Some("--send".to_owned()));
        link.set_name(Some(LABEL.to_owned()));
        link.create_lnk(send_to()?).map_err(io::Error::other)
    }

    pub fn uninstall() -> io::Result<()> {
        let hkcu = RegKey::predef(HKEY_CURRENT_USER);
        for class in WINDOWS_CLASSES {
            match hkcu.delete_subkey_all(verb_key(class)) {
                Ok(()) => {}
                Err(e) if e.kind() == io::ErrorKind::NotFound => {}
                Err(e) => return Err(e),
            }
        }
        match std::fs::remove_file(send_to()?) {
            Ok(()) => Ok(()),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
            Err(e) => Err(e),
        }
    }

    pub fn installed() -> bool {
        let hkcu = RegKey::predef(HKEY_CURRENT_USER);
        WINDOWS_CLASSES
            .iter()
            .all(|class| hkcu.open_subkey(verb_key(class)).is_ok())
            && send_to().is_ok_and(|p| p.is_file())
    }
}

/// Adds the entries for `exe` (the app's own executable).
pub fn install(exe: &Path) -> io::Result<()> {
    #[cfg(windows)]
    return windows::install(exe);
    #[cfg(not(windows))]
    install_linux(&data_home().ok_or_else(no_home)?, exe)
}

pub fn uninstall() -> io::Result<()> {
    #[cfg(windows)]
    return windows::uninstall();
    #[cfg(not(windows))]
    uninstall_linux(&data_home().ok_or_else(no_home)?)
}

pub fn installed() -> bool {
    #[cfg(windows)]
    return windows::installed();
    #[cfg(not(windows))]
    data_home().is_some_and(|d| installed_linux(&d))
}

#[cfg(not(windows))]
fn no_home() -> io::Error {
    io::Error::other("no home directory")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_nautilus_script_quotes_the_path() {
        let s = nautilus_script(Path::new("/opt/it's $HOME/darkp2p"));
        assert!(s.starts_with("#!/bin/sh\n"));
        assert!(
            s.ends_with("exec '/opt/it'\\''s $HOME/darkp2p' --send \"$@\"\n"),
            "{s}"
        );
    }

    #[test]
    fn the_dolphin_menu_quotes_the_path() {
        let m = dolphin_menu(Path::new("/opt/a \"b\" 100%/darkp2p"));
        assert!(
            m.contains("Exec=\"/opt/a \\\\\"b\\\\\" 100%%/darkp2p\" --send %F\n"),
            "{m}"
        );
        assert!(m.contains("MimeType=all/allfiles;inode/directory;"));
        assert!(m.contains(&format!("Name={LABEL}\n")));
    }

    #[test]
    fn the_windows_verb() {
        assert_eq!(
            windows_command(Path::new(r"C:\Program Files\darkp2p\darkp2p-app.exe")),
            r#""C:\Program Files\darkp2p\darkp2p-app.exe" --send "%1""#
        );
    }

    #[test]
    fn linux_entries_install_and_go() {
        let base = std::env::temp_dir().join(format!("darkp2p-shell-{}", std::process::id()));
        let exe = Path::new("/usr/bin/darkp2p-app");
        assert!(!installed_linux(&base));
        install_linux(&base, exe).unwrap();
        install_linux(&base, exe).unwrap();
        assert!(installed_linux(&base));
        let [script, menu] = linux_paths(&base);
        assert_eq!(
            std::fs::read_to_string(&script).unwrap(),
            nautilus_script(exe)
        );
        assert_eq!(std::fs::read_to_string(&menu).unwrap(), dolphin_menu(exe));
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(&script).unwrap().permissions().mode();
            assert_eq!(mode & 0o777, 0o755);
        }
        uninstall_linux(&base).unwrap();
        uninstall_linux(&base).unwrap();
        assert!(!installed_linux(&base));
        assert!(!script.exists() && !menu.exists());
        std::fs::remove_dir_all(base).unwrap();
    }
}
