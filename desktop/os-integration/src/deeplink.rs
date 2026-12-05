//! What the app was asked to do by its command line: a `darkp2p://` link the
//! OS handed over, a pasted `https://` room link, or files to send from the
//! file manager. A link only ever becomes a [`JoinRequest`], which the user
//! must confirm: a web page can open `darkp2p://` but cannot put the app in a
//! room by itself.
//!
//! The fragment (room ID and key) goes into the [`RoomLink`] and nowhere
//! else: nothing here fetches, logs or shows it.

use std::path::PathBuf;

use protocol::link::RoomLink;

/// The app's own URL scheme.
pub const SCHEME: &str = "darkp2p";

/// Longer than any room link (an origin of at most 255 bytes, 64 hex digits
/// of room ID and 43 of key); anything longer is refused unread.
pub const MAX_LINK_BYTES: usize = 2048;

/// Files handed over at once from the file manager; more are refused, not cut.
pub const MAX_SEND_PATHS: usize = 1000;

/// The argument that puts file-manager paths after it.
pub const SEND_FLAG: &str = "--send";

/// A room to join, once the user says yes.
pub struct JoinRequest {
    link: RoomLink,
}

impl std::fmt::Debug for JoinRequest {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("JoinRequest(***)")
    }
}

impl JoinRequest {
    /// The server, for the question the user answers: never the fragment.
    pub fn server(&self) -> &str {
        &self.link.origin
    }

    /// The link itself, once the user has agreed to join.
    pub fn into_link(self) -> RoomLink {
        self.link
    }
}

/// `darkp2p://<host>[:port][/…]#<room>:<key>`, or a full `https://` (or
/// onion `http://`) room link. The `darkp2p://` form reaches an onion or
/// loopback host over `http`, any other over `https`, as the page does.
pub fn parse_link(text: &str) -> Option<JoinRequest> {
    let text = text.trim();
    if text.len() > MAX_LINK_BYTES {
        return None;
    }
    let (base, fragment) = text.split_once('#')?;
    let link = match split_scheme(base) {
        Some((scheme, rest)) if scheme.eq_ignore_ascii_case(SCHEME) => {
            let authority = rest
                .strip_prefix("//")?
                .split(['/', '?'])
                .next()
                .unwrap_or_default();
            if authority.is_empty() {
                return None;
            }
            let host = authority
                .rsplit_once(':')
                .map_or(authority, |(h, _)| h)
                .to_ascii_lowercase();
            let scheme = if host.ends_with(".onion") || host == "127.0.0.1" || host == "localhost" {
                "http"
            } else {
                "https"
            };
            RoomLink::parse(&format!("{scheme}://{authority}#{fragment}"))?
        }
        Some((scheme, _))
            if scheme.eq_ignore_ascii_case("https") || scheme.eq_ignore_ascii_case("http") =>
        {
            RoomLink::parse(text)?
        }
        _ => return None,
    };
    Some(JoinRequest { link })
}

fn split_scheme(base: &str) -> Option<(&str, &str)> {
    let (scheme, rest) = base.split_once(':')?;
    let ok = !scheme.is_empty()
        && scheme.starts_with(|c: char| c.is_ascii_alphabetic())
        && scheme
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '+' | '-' | '.'));
    ok.then_some((scheme, rest))
}

/// One thing the command line asks for.
#[derive(Debug)]
pub enum Launch {
    /// Bring the window up (no arguments, or nothing usable).
    Show,
    Join(JoinRequest),
    /// Offer these to the peer of the current room.
    Send(Vec<PathBuf>),
}

impl Launch {
    /// Relative `--send` paths made absolute against `cwd`: the directory
    /// of the launch that gave them, which a running app (handed the
    /// arguments of a second launch) does not share.
    pub fn resolved_against(self, cwd: &std::path::Path) -> Self {
        match self {
            Self::Send(paths) => Self::Send(
                paths
                    .into_iter()
                    .map(|p| if p.is_relative() { cwd.join(p) } else { p })
                    .collect(),
            ),
            other => other,
        }
    }
}

/// Why a command line was not followed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LaunchError {
    /// A link that is not a darkp2p room link. It is not echoed back.
    NotARoomLink,
    TooManyFiles,
    /// `--send` with nothing after it.
    NoFiles,
}

impl std::fmt::Display for LaunchError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::NotARoomLink => "That is not a darkp2p room link.",
            Self::TooManyFiles => "Too many files at once.",
            Self::NoFiles => "No files were given.",
        })
    }
}

/// The app's arguments, without the program name: none, one link, or
/// `--send <path>...`. Unknown options from the OS or a launcher (`--flag`)
/// before them are skipped.
pub fn parse_args(args: &[String]) -> Result<Launch, LaunchError> {
    let mut rest = args
        .iter()
        .skip_while(|a| a.starts_with("--") && *a != SEND_FLAG);
    let Some(first) = rest.next() else {
        return Ok(Launch::Show);
    };
    if first == SEND_FLAG {
        let paths: Vec<PathBuf> = rest.take(MAX_SEND_PATHS + 1).map(PathBuf::from).collect();
        return match paths.len() {
            0 => Err(LaunchError::NoFiles),
            n if n > MAX_SEND_PATHS => Err(LaunchError::TooManyFiles),
            _ => Ok(Launch::Send(paths)),
        };
    }
    parse_link(first)
        .map(Launch::Join)
        .ok_or(LaunchError::NotARoomLink)
}

#[cfg(test)]
mod tests {
    use super::*;

    const FRAG: &str =
        "0123456789abcdef0123456789abcdef:AAECAwQFBgcICQoLDA0ODxAREhMUFRYXGBkaGxwdHh8";

    fn args(s: &[&str]) -> Vec<String> {
        s.iter().map(|a| (*a).to_owned()).collect()
    }

    #[test]
    fn scheme_links_map_to_the_page_origin() {
        for (raw, origin) in [
            (
                format!("darkp2p://darkp2p.com#{FRAG}"),
                "https://darkp2p.com",
            ),
            (
                format!("darkp2p://darkp2p.com/#{FRAG}"),
                "https://darkp2p.com",
            ),
            (
                format!("DarkP2P://DarkP2P.com/x?y=1#{FRAG}"),
                "https://darkp2p.com",
            ),
            (
                format!("darkp2p://example.org:8443#{FRAG}"),
                "https://example.org:8443",
            ),
            (
                format!("darkp2p://127.0.0.1:3000#{FRAG}"),
                "http://127.0.0.1:3000",
            ),
            (
                format!(
                    "darkp2p://abcdefghijklmnopqrstuvwxyz234567abcdefghijklmnopqrstuvwx.onion#{FRAG}"
                ),
                "http://abcdefghijklmnopqrstuvwxyz234567abcdefghijklmnopqrstuvwx.onion",
            ),
            (
                format!("  https://darkp2p.com/#{FRAG}\n"),
                "https://darkp2p.com",
            ),
        ] {
            let req = parse_link(&raw).unwrap_or_else(|| panic!("{raw}"));
            assert_eq!(req.server(), origin, "{raw}");
            let link = req.into_link();
            assert_eq!(link.fragment(), FRAG);
        }
    }

    #[test]
    fn anything_else_is_refused() {
        for raw in [
            String::new(),
            "darkp2p://darkp2p.com".to_owned(),
            format!("darkp2p://#{FRAG}"),
            format!("darkp2p:darkp2p.com#{FRAG}"),
            format!("darkp2p://user@evil.example#{FRAG}"),
            format!("http://darkp2p.com/#{FRAG}"),
            format!("javascript://darkp2p.com/#{FRAG}"),
            format!("file:///etc/passwd#{FRAG}"),
            "darkp2p://darkp2p.com#nothex:key".to_owned(),
            format!("darkp2p://darkp2p.com#{FRAG}:extra"),
            format!("darkp2p://{}.com#{FRAG}", "a".repeat(MAX_LINK_BYTES)),
        ] {
            assert!(parse_link(&raw).is_none(), "{raw}");
        }
    }

    #[test]
    fn the_fragment_is_never_shown() {
        let req = parse_link(&format!("darkp2p://darkp2p.com#{FRAG}")).unwrap();
        let shown = format!("{req:?} {}", LaunchError::NotARoomLink);
        let shown = format!("{shown} {:?}", Launch::Join(req));
        assert!(
            !shown.contains("0123456789abcdef") && !shown.contains("AAECAw"),
            "{shown}"
        );
        let req = parse_link(&format!("darkp2p://darkp2p.com#{FRAG}")).unwrap();
        assert!(!req.server().contains('#'));
    }

    #[test]
    fn command_lines() {
        assert!(matches!(parse_args(&[]), Ok(Launch::Show)));
        assert!(matches!(
            parse_args(&args(&["--no-sandbox"])),
            Ok(Launch::Show)
        ));
        let link = format!("darkp2p://darkp2p.com#{FRAG}");
        assert!(matches!(parse_args(&args(&[&link])), Ok(Launch::Join(_))));
        assert!(matches!(
            parse_args(&args(&["--flag", &link])),
            Ok(Launch::Join(_))
        ));
        match parse_args(&args(&["--send", "a b.txt", "--odd-name"])) {
            Ok(Launch::Send(p)) => {
                assert_eq!(p, [PathBuf::from("a b.txt"), PathBuf::from("--odd-name")])
            }
            other => panic!("{other:?}"),
        }
        assert_eq!(
            parse_args(&args(&["--send"])).unwrap_err(),
            LaunchError::NoFiles
        );
        let many: Vec<String> = std::iter::once("--send".to_owned())
            .chain((0..=MAX_SEND_PATHS).map(|i| i.to_string()))
            .collect();
        assert_eq!(parse_args(&many).unwrap_err(), LaunchError::TooManyFiles);
        assert_eq!(
            parse_args(&args(&["https://example.org/page"])).unwrap_err(),
            LaunchError::NotARoomLink
        );
    }

    #[test]
    fn relative_paths_resolve_against_the_launchs_directory() {
        let cwd = std::env::temp_dir();
        let abs = cwd.join("b");
        let launch = parse_args(&args(&["--send", "a", abs.to_str().unwrap()]))
            .unwrap()
            .resolved_against(&cwd);
        match launch {
            Launch::Send(p) => assert_eq!(p, [cwd.join("a"), abs]),
            other => panic!("{other:?}"),
        }
    }
}
