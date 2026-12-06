//! The user's choices, in `settings.json` in the app's config folder. Never
//! a room link, a token or a claim: those are in the keychain or nowhere.

use std::path::{Path, PathBuf};

use protocol::json::{self, JsonValue};
use serde::{Deserialize, Serialize};

/// The server new rooms are made on.
pub const DEFAULT_SERVER: &str = "https://darkp2p.com";
/// Larger files are not read: settings are a few hundred bytes.
pub const MAX_SETTINGS_BYTES: u64 = 16 * 1024;
pub const FILE_NAME: &str = "settings.json";

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Settings {
    /// Where received files go; None: the OS download folder.
    pub download_dir: Option<PathBuf>,
    /// Unpack a received `.tar` (a folder sent as one archive).
    pub extract: bool,
    pub hide_ip: bool,
    pub force_relay: bool,
    pub tor: bool,
    /// The Tor SOCKS port on 127.0.0.1; None: 9050, then 9150.
    pub socks_port: Option<u16>,
    pub server: String,
    pub notify: bool,
    /// File names in notifications (they can sync to other devices).
    pub notify_names: bool,
    /// Look for a new version when the app starts. Off unless the user
    /// turns it on (decision D-3): the app otherwise asks only when told to.
    pub update_check: bool,
    /// The first-run question about `update_check` has been answered.
    pub update_asked: bool,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            download_dir: None,
            extract: false,
            hide_ip: false,
            force_relay: false,
            tor: false,
            socks_port: None,
            server: DEFAULT_SERVER.to_owned(),
            notify: true,
            notify_names: false,
            update_check: false,
            update_asked: false,
        }
    }
}

impl Settings {
    /// Corrects what cannot be used: a server that is not an origin, port 0,
    /// a download folder that is not absolute.
    pub fn sanitized(mut self) -> Self {
        self.server = protocol::link::normalize_origin(&self.server)
            .unwrap_or_else(|| DEFAULT_SERVER.to_owned());
        if self.socks_port == Some(0) {
            self.socks_port = None;
        }
        if self
            .download_dir
            .as_deref()
            .is_some_and(|d| !d.is_absolute())
        {
            self.download_dir = None;
        }
        self
    }

    pub fn to_json(&self) -> String {
        let b = JsonValue::Bool;
        json::stringify(&json::obj([
            (
                "downloadDir",
                self.download_dir
                    .as_ref()
                    .map(|d| json::str(d.to_string_lossy())),
            ),
            ("extract", Some(b(self.extract))),
            ("hideIp", Some(b(self.hide_ip))),
            ("forceRelay", Some(b(self.force_relay))),
            ("tor", Some(b(self.tor))),
            (
                "socksPort",
                self.socks_port.map(|p| json::num(i64::from(p))),
            ),
            ("server", Some(json::str(&self.server))),
            ("notify", Some(b(self.notify))),
            ("notifyNames", Some(b(self.notify_names))),
            ("updateCheck", Some(b(self.update_check))),
            ("updateAsked", Some(b(self.update_asked))),
        ]))
    }

    /// Anything missing or malformed takes its default.
    pub fn from_json(text: &str) -> Self {
        let d = Self::default();
        let Ok(v) = json::parse(text) else {
            return d;
        };
        let Some(o) = v.as_obj() else {
            return d;
        };
        let flag =
            |k: &str, default: bool| o.get(k).and_then(JsonValue::as_bool).unwrap_or(default);
        Self {
            download_dir: o
                .get("downloadDir")
                .and_then(JsonValue::as_str)
                .map(PathBuf::from),
            extract: flag("extract", d.extract),
            hide_ip: flag("hideIp", d.hide_ip),
            force_relay: flag("forceRelay", d.force_relay),
            tor: flag("tor", d.tor),
            socks_port: o
                .get("socksPort")
                .and_then(JsonValue::as_safe_integer)
                .and_then(|p| u16::try_from(p).ok()),
            server: o
                .get("server")
                .and_then(JsonValue::as_str)
                .map_or(d.server.clone(), str::to_owned),
            notify: flag("notify", d.notify),
            notify_names: flag("notifyNames", d.notify_names),
            update_check: flag("updateCheck", d.update_check),
            update_asked: flag("updateAsked", d.update_asked),
        }
        .sanitized()
    }

    pub fn load(dir: &Path) -> Self {
        let path = dir.join(FILE_NAME);
        match std::fs::metadata(&path) {
            Ok(m) if m.len() <= MAX_SETTINGS_BYTES => std::fs::read_to_string(&path)
                .map(|t| Self::from_json(&t))
                .unwrap_or_default(),
            _ => Self::default(),
        }
    }

    /// Written beside, then renamed: a crash never leaves half a file.
    pub fn save(&self, dir: &Path) -> std::io::Result<()> {
        std::fs::create_dir_all(dir)?;
        let tmp = dir.join(format!("{FILE_NAME}.tmp"));
        std::fs::write(&tmp, self.to_json())?;
        std::fs::rename(&tmp, dir.join(FILE_NAME))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trip_and_defaults() {
        let s = Settings {
            download_dir: Some(std::env::temp_dir()),
            extract: true,
            hide_ip: true,
            tor: true,
            socks_port: Some(9150),
            notify_names: true,
            ..Settings::default()
        };
        assert_eq!(Settings::from_json(&s.to_json()), s);
        assert_eq!(Settings::from_json("nonsense"), Settings::default());
        assert_eq!(Settings::from_json("[]"), Settings::default());
        let bad = Settings::from_json(
            r#"{"server":"http://evil.example","socksPort":0,"downloadDir":"relative/dir","tor":"yes"}"#,
        );
        assert_eq!(bad, Settings::default());
        let custom = Settings::from_json(r#"{"server":"https://Example.org:443/x"}"#);
        assert_eq!(custom.server, "https://example.org");
    }

    #[test]
    fn nothing_secret_is_written() {
        let json = Settings::default().to_json();
        for word in ["token", "link", "room", "claim", "order"] {
            assert!(
                !json.to_ascii_lowercase().contains(word),
                "{word} in {json}"
            );
        }
    }

    #[test]
    fn save_and_load() {
        let dir = std::env::temp_dir().join(format!("darkp2p-settings-{}", std::process::id()));
        let s = Settings {
            hide_ip: true,
            ..Settings::default()
        };
        s.save(&dir).unwrap();
        assert_eq!(Settings::load(&dir), s);
        std::fs::write(
            dir.join(FILE_NAME),
            "x".repeat(MAX_SETTINGS_BYTES as usize + 1),
        )
        .unwrap();
        assert_eq!(Settings::load(&dir), Settings::default());
        std::fs::remove_dir_all(dir).unwrap();
    }
}
