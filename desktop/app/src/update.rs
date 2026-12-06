//! The in-app updater (decision D-3 in docs/improvements/PLAN.md).
//!
//! * It asks only when the user asks, or at startup when they turned that on.
//! * One GET of the static manifest, the same for everyone: no version,
//!   system or identifier in the request.
//! * In Tor mode every request goes through the Tor SOCKS proxy by name
//!   (SOCKS5h), to the onion service when this build knows it. Nothing here
//!   connects directly while Tor mode is on.
//! * An installer runs only after its signature verifies against the updater
//!   key compiled into the app, for a version newer than this one, with that
//!   version inside the signed comment.
//!
//! Tauri's updater plugin does the request, the signature check and the
//! install. This module decides where it may connect and what it may accept.

use std::net::SocketAddr;
use std::time::Duration;

use tauri::{AppHandle, Runtime, Url};
use tauri_plugin_updater::{Update, UpdaterExt};

/// Releases come from here, whatever server the rooms use.
pub const UPDATE_ORIGIN: &str = "https://darkp2p.com";
pub const MANIFEST_PATH: &str = "/downloads/latest.json";
/// The updater key (`desktop/packaging/keys/updater.pub`, base64 of the
/// file), set by build.rs. A build without it cannot update itself.
pub const PUBKEY: Option<&str> = option_env!("DARKP2P_UPDATER_PUBKEY");
/// The onion service of [`UPDATE_ORIGIN`] (`desktop/packaging/keys/onion-host`),
/// set by build.rs when that file exists.
pub const ONION_HOST: Option<&str> = option_env!("DARKP2P_UPDATE_ONION");

const CLEARNET_TIMEOUT: Duration = Duration::from_secs(120);
/// A circuit to an onion service, then tens of megabytes through it.
const TOR_TIMEOUT: Duration = Duration::from_secs(900);

/// Whether this build can update itself.
pub fn available() -> bool {
    PUBKEY.is_some()
}

/// Where the manifest is asked for: the onion service in Tor mode when the
/// build knows it, the site otherwise (through Tor all the same in Tor mode).
pub fn manifest_url(tor: bool, onion: Option<&str>) -> Result<Url, String> {
    let origin = match onion {
        Some(host) if tor => {
            if !is_onion_host(host) {
                return Err("This build has a bad onion address for updates.".to_owned());
            }
            format!("http://{host}")
        }
        _ => UPDATE_ORIGIN.to_owned(),
    };
    Url::parse(&format!("{origin}{MANIFEST_PATH}")).map_err(|_| "Bad update address.".to_owned())
}

fn is_onion_host(host: &str) -> bool {
    host.strip_suffix(".onion").is_some_and(|name| {
        name.len() == 56
            && name
                .bytes()
                .all(|b| b.is_ascii_lowercase() || (b'2'..=b'7').contains(&b))
    })
}

/// The Tor proxy for the updater's requests. `socks5h`: the proxy resolves
/// every name. The credentials only pick a circuit of their own
/// (`IsolateSOCKSAuth`), apart from the rooms'.
pub fn proxy_url(socks: SocketAddr, isolation: &str) -> Result<Url, String> {
    if !socks.ip().is_loopback() {
        return Err("The Tor proxy must be on this machine.".to_owned());
    }
    Url::parse(&format!("socks5h://update:{isolation}@{socks}"))
        .map_err(|_| "Bad Tor proxy address.".to_owned())
}

/// The manifest is not signed, so its download address is not trusted to
/// point anywhere: it must be this version's own file under `/downloads/` on
/// the origin the manifest came from. Plain http only for an onion service
/// (`local_http`: and, in tests only, for a manifest served from this machine).
pub fn check_download_url(
    manifest: &Url,
    download: &Url,
    version: &str,
    local_http: bool,
) -> Result<(), String> {
    let refuse =
        || "The update list points somewhere it should not; nothing was downloaded.".to_owned();
    let version_ok = !version.is_empty()
        && version.split('.').count() == 3
        && version
            .split('.')
            .all(|p| !p.is_empty() && p.len() <= 5 && p.bytes().all(|b| b.is_ascii_digit()));
    if !version_ok {
        return Err(refuse());
    }
    let same_origin = download.scheme() == manifest.scheme()
        && download.host_str() == manifest.host_str()
        && download.port_or_known_default() == manifest.port_or_known_default();
    let scheme_ok = match download.scheme() {
        "https" => true,
        "http" => download.host_str().is_some_and(is_onion_host) || local_http,
        _ => false,
    };
    let prefix = format!("/downloads/v{version}/darkp2p-{version}-");
    let name_ok = download.path().strip_prefix(&prefix).is_some_and(|rest| {
        !rest.is_empty()
            && rest
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
    });
    if same_origin
        && scheme_ok
        && name_ok
        && download.query().is_none()
        && download.fragment().is_none()
        && download.username().is_empty()
        && download.password().is_none()
    {
        Ok(())
    } else {
        Err(refuse())
    }
}

/// How the requests leave the machine.
#[derive(Debug, Clone)]
pub enum Route {
    Direct,
    Tor {
        socks: SocketAddr,
        isolation: String,
    },
}

/// Everything a check needs; tests point it at a local copy of the layout.
#[derive(Debug, Clone)]
pub struct Source {
    pub manifest: Url,
    pub pubkey: String,
    pub route: Route,
    /// Tests only: the file an AppImage update replaces (the running
    /// AppImage otherwise), with the manifest on this machine over http.
    #[cfg(test)]
    pub test_target: Option<std::path::PathBuf>,
}

impl Source {
    /// The real one, for this build and the user's network choice.
    pub fn for_build(route: Route) -> Result<Self, String> {
        let pubkey = PUBKEY.ok_or("This build cannot update itself: it has no update key.")?;
        Ok(Self {
            manifest: manifest_url(matches!(route, Route::Tor { .. }), ONION_HOST)?,
            pubkey: pubkey.to_owned(),
            route,
            #[cfg(test)]
            test_target: None,
        })
    }
}

/// What the plugin's errors mean to the user. Its messages can hold a URL or
/// a path; none of that is shown or logged.
fn explain(e: &tauri_plugin_updater::Error) -> String {
    use tauri_plugin_updater::Error as E;
    match e {
        E::Minisign(_) | E::Base64(_) | E::SignatureUtf8(_) => {
            "The update's signature did not verify; it was not installed.".to_owned()
        }
        E::MissingSignedVersion | E::SignedVersionMismatch { .. } => {
            "The update is signed for another version; it was not installed.".to_owned()
        }
        E::Reqwest(_) | E::Network(_) => "The update server could not be reached.".to_owned(),
        E::ReleaseNotFound | E::TargetNotFound(_) | E::TargetsNotFound(_) => {
            "The update list has no build for this system.".to_owned()
        }
        E::Serialization(_) | E::Semver(_) | E::UrlParse(_) => {
            "The update list could not be read.".to_owned()
        }
        _ => "The update could not be installed.".to_owned(),
    }
}

/// Redirects: https only, three at most (see `check`).
fn redirect_policy() -> reqwest::redirect::Policy {
    reqwest::redirect::Policy::custom(|attempt| {
        if attempt.previous().len() >= 3 {
            attempt.error("too many redirects")
        } else if attempt.url().scheme() == "https" {
            attempt.follow()
        } else {
            attempt.stop()
        }
    })
}

/// Asks `source` for a version newer than this one. `Ok(None)`: up to date.
pub async fn check<R: Runtime>(
    app: &AppHandle<R>,
    source: &Source,
) -> Result<Option<Update>, String> {
    let mut builder = app
        .updater_builder()
        .pubkey(source.pubkey.clone())
        .endpoints(vec![source.manifest.clone()])
        .map_err(|e| explain(&e))?
        // Newer only. The plugin's default is the same; stated here so that
        // no configuration can turn a downgrade into an update.
        .version_comparator(|current, remote| remote.version > current)
        // With DOWNLOADS_UPSTREAM set, the site sends installers on to the
        // release host (a 302). Such a hop is followed only to https, at most
        // three times. Wherever the bytes come from, `install` takes them only
        // if they carry the updater key's signature for this version.
        .configure_client(|client| client.redirect(redirect_policy()));
    builder = match &source.route {
        Route::Direct => builder.no_proxy().timeout(CLEARNET_TIMEOUT),
        Route::Tor { socks, isolation } => builder
            .proxy(proxy_url(*socks, isolation)?)
            .timeout(TOR_TIMEOUT),
    };
    #[cfg(test)]
    let local_http = source.test_target.is_some();
    #[cfg(not(test))]
    let local_http = false;
    #[cfg(test)]
    if let Some(target) = &source.test_target {
        builder = builder.executable_path(target);
    }
    let updater = builder.build().map_err(|e| explain(&e))?;
    let Some(update) = updater.check().await.map_err(|e| explain(&e))? else {
        return Ok(None);
    };
    check_download_url(
        &source.manifest,
        &update.download_url,
        &update.version,
        local_http,
    )?;
    Ok(Some(update))
}

/// Downloads `update`, verifies it and hands it to the system's installer.
/// On Windows the app exits when the installer starts.
pub async fn install(update: &Update) -> Result<(), String> {
    let bytes = update
        .download(|_, _| {}, || {})
        .await
        .map_err(|e| explain(&e))?;
    update.install(bytes).map_err(|e| explain(&e))
}

#[cfg(test)]
mod tests {
    use super::*;

    const ONION: &str = "abcdefghijklmnopqrstuvwxyz234567abcdefghijklmnopqrstuvwx.onion";

    #[test]
    fn manifest_is_the_site_or_the_onion_service_in_tor_mode() {
        let site = "https://darkp2p.com/downloads/latest.json";
        assert_eq!(manifest_url(false, None).unwrap().as_str(), site);
        assert_eq!(manifest_url(false, Some(ONION)).unwrap().as_str(), site);
        assert_eq!(manifest_url(true, None).unwrap().as_str(), site);
        assert_eq!(
            manifest_url(true, Some(ONION)).unwrap().as_str(),
            format!("http://{ONION}/downloads/latest.json")
        );
        assert!(manifest_url(true, Some("example.com")).is_err());
        assert!(manifest_url(true, Some("short.onion")).is_err());
    }

    #[test]
    fn proxy_resolves_names_itself_and_is_local() {
        let p = proxy_url("127.0.0.1:9050".parse().unwrap(), "abc").unwrap();
        assert_eq!(p.scheme(), "socks5h");
        assert_eq!((p.username(), p.password()), ("update", Some("abc")));
        assert_eq!(p.port(), Some(9050));
        assert!(proxy_url("192.0.2.1:9050".parse().unwrap(), "abc").is_err());
    }

    #[test]
    fn download_must_be_this_versions_file_on_the_manifests_origin() {
        let site = manifest_url(false, None).unwrap();
        let onion = manifest_url(true, Some(ONION)).unwrap();
        let ok =
            |m: &Url, d: &str, v: &str| check_download_url(m, &Url::parse(d).unwrap(), v, false);
        assert!(
            ok(
                &site,
                "https://darkp2p.com/downloads/v1.2.3/darkp2p-1.2.3-linux-x86_64.AppImage",
                "1.2.3"
            )
            .is_ok()
        );
        assert!(
            ok(
                &onion,
                &format!("http://{ONION}/downloads/v1.2.3/darkp2p-1.2.3-linux-amd64.deb"),
                "1.2.3"
            )
            .is_ok()
        );
        for bad in [
            // Another host, a subdomain, a port, plain http, credentials.
            "https://example.com/downloads/v1.2.3/darkp2p-1.2.3-linux-amd64.deb",
            "https://evil.darkp2p.com/downloads/v1.2.3/darkp2p-1.2.3-linux-amd64.deb",
            "https://darkp2p.com:8443/downloads/v1.2.3/darkp2p-1.2.3-linux-amd64.deb",
            "http://darkp2p.com/downloads/v1.2.3/darkp2p-1.2.3-linux-amd64.deb",
            "https://user@darkp2p.com/downloads/v1.2.3/darkp2p-1.2.3-linux-amd64.deb",
            // Another version's file, another folder, a query, a nested path.
            "https://darkp2p.com/downloads/v1.2.2/darkp2p-1.2.2-linux-amd64.deb",
            "https://darkp2p.com/downloads/v1.2.3/darkp2p-1.2.2-linux-amd64.deb",
            "https://darkp2p.com/elsewhere/v1.2.3/darkp2p-1.2.3-linux-amd64.deb",
            "https://darkp2p.com/downloads/v1.2.3/darkp2p-1.2.3-linux-amd64.deb?x=1",
            "https://darkp2p.com/downloads/v1.2.3/darkp2p-1.2.3-/x.deb",
            "https://darkp2p.com/downloads/v1.2.3/darkp2p-1.2.3-",
        ] {
            assert!(ok(&site, bad, "1.2.3").is_err(), "{bad}");
        }
        // The onion manifest never sends a download to the clearnet site, or back.
        assert!(
            ok(
                &onion,
                "https://darkp2p.com/downloads/v1.2.3/darkp2p-1.2.3-linux-amd64.deb",
                "1.2.3"
            )
            .is_err()
        );
        assert!(
            ok(
                &site,
                &format!("http://{ONION}/downloads/v1.2.3/darkp2p-1.2.3-linux-amd64.deb"),
                "1.2.3"
            )
            .is_err()
        );
        // A version that is not X.Y.Z never reaches a path.
        for v in ["", "1.2", "1.2.3.4", "1.2.x", "../1.2.3", "1.2.3-beta"] {
            let d = format!("https://darkp2p.com/downloads/v{v}/darkp2p-{v}-linux-amd64.deb");
            if let Ok(url) = Url::parse(&d) {
                assert!(check_download_url(&site, &url, v, false).is_err(), "{v}");
            }
        }
    }

    // ---- end to end, against a local copy of the downloads layout ----
    //
    // The fixtures in tests/fixtures/update/ are a small "AppImage" and
    // signatures made with a throwaway key (see the README there).

    // Linux only: the install step replaces an AppImage.
    #[cfg(target_os = "linux")]
    mod local_site {
        use super::*;
        use std::collections::HashMap;
        use std::io::{Read, Write};
        use std::net::TcpListener;
        use std::sync::{Arc, Mutex};

        const FILE: &str = "darkp2p-1.0.1-linux-x86_64.AppImage";
        /// A stored body that starts with this is a 302 to the rest of it.
        const REDIRECT: &[u8] = b"\0redirect ";
        const OLD: &[u8] = b"\x7fELF the installed version, which an update replaces.........\n";

        fn fixture(name: &str) -> Vec<u8> {
            std::fs::read(format!(
                "{}/tests/fixtures/update/{name}",
                env!("CARGO_MANIFEST_DIR")
            ))
            .unwrap()
        }

        fn b64(bytes: &[u8]) -> String {
            const T: &[u8; 64] =
                b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
            let mut out = String::new();
            for c in bytes.chunks(3) {
                let n = c.iter().fold(0u32, |a, b| (a << 8) | u32::from(*b)) << (8 * (3 - c.len()));
                for i in 0..4 {
                    out.push(if i <= c.len() {
                        T[((n >> (18 - 6 * i)) & 63) as usize] as char
                    } else {
                        '='
                    });
                }
            }
            out
        }

        /// Serves `files` (path -> body) on 127.0.0.1 and records each request path.
        struct Site {
            origin: String,
            files: Arc<Mutex<HashMap<String, Vec<u8>>>>,
            hits: Arc<Mutex<Vec<String>>>,
        }

        impl Site {
            fn start() -> Self {
                let listener = TcpListener::bind("127.0.0.1:0").unwrap();
                let origin = format!("http://{}", listener.local_addr().unwrap());
                let files: Arc<Mutex<HashMap<String, Vec<u8>>>> = Arc::default();
                let hits: Arc<Mutex<Vec<String>>> = Arc::default();
                let (f, h) = (files.clone(), hits.clone());
                std::thread::spawn(move || {
                    for stream in listener.incoming() {
                        let Ok(mut stream) = stream else { continue };
                        let mut head = Vec::new();
                        let mut byte = [0u8; 1];
                        while !head.ends_with(b"\r\n\r\n") && head.len() < 8192 {
                            if stream.read(&mut byte).unwrap_or(0) == 0 {
                                break;
                            }
                            head.push(byte[0]);
                        }
                        let text = String::from_utf8_lossy(&head);
                        let path = text.split(' ').nth(1).unwrap_or_default().to_owned();
                        // What the request says about its sender, for the privacy check.
                        h.lock().unwrap().push(text.to_string());
                        let body = f.lock().unwrap().get(&path).cloned();
                        let response = match body {
                        Some(b) if b.starts_with(REDIRECT) => format!(
                            "HTTP/1.1 302 Found\r\nLocation: {}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
                            String::from_utf8_lossy(&b[REDIRECT.len()..])
                        )
                        .into_bytes(),
                        Some(b) => {
                            let mut r = format!("HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n", b.len()).into_bytes();
                            r.extend_from_slice(&b);
                            r
                        }
                        None => b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n".to_vec(),
                    };
                        let _ = stream.write_all(&response);
                    }
                });
                Self {
                    origin,
                    files,
                    hits,
                }
            }

            fn put(&self, path: &str, body: Vec<u8>) {
                self.files.lock().unwrap().insert(path.to_owned(), body);
            }

            /// A release `version` whose manifest carries `sig` and points at `url`.
            fn publish(&self, version: &str, sig: &str, url: &str, file: Vec<u8>) {
                let entry = serde_json::json!({ "signature": b64(&fixture(sig)), "url": url });
                let manifest = serde_json::json!({
                    "version": version,
                    "notes": "test",
                    "pub_date": "2026-01-01T00:00:00Z",
                    "platforms": { "linux-x86_64": entry.clone(), "linux-x86_64-appimage": entry },
                });
                self.put(MANIFEST_PATH, manifest.to_string().into_bytes());
                self.put(&format!("/downloads/v1.0.1/{FILE}"), file);
            }

            fn file_url(&self) -> String {
                format!("{}/downloads/v1.0.1/{FILE}", self.origin)
            }

            fn requests(&self, path: &str) -> usize {
                let line = format!("GET {path} ");
                self.hits
                    .lock()
                    .unwrap()
                    .iter()
                    .filter(|h| h.starts_with(&line))
                    .count()
            }
        }

        struct Installed {
            _dir: tempfile::TempDir,
            path: std::path::PathBuf,
        }

        fn installed() -> Installed {
            let dir = tempfile::tempdir().unwrap();
            let path = dir.path().join("darkp2p.AppImage");
            std::fs::write(&path, OLD).unwrap();
            Installed { _dir: dir, path }
        }

        fn app() -> tauri::App<tauri::test::MockRuntime> {
            let mut context = tauri::test::mock_context(tauri::test::noop_assets());
            // The app's own updater settings, from tauri.conf.json.
            let conf: serde_json::Value =
                serde_json::from_str(include_str!("../tauri.conf.json")).unwrap();
            context
                .config_mut()
                .plugins
                .0
                .insert("updater".to_owned(), conf["plugins"]["updater"].clone());
            tauri::test::mock_builder()
                .plugin(tauri_plugin_updater::Builder::new().build())
                .build(context)
                .unwrap()
        }

        fn source(site: &Site, target: &Installed) -> Source {
            Source {
                manifest: Url::parse(&format!("{}{MANIFEST_PATH}", site.origin)).unwrap(),
                pubkey: b64(&fixture("updater.pub")),
                route: Route::Direct,
                test_target: Some(target.path.clone()),
            }
        }

        #[tokio::test(flavor = "multi_thread")]
        async fn updates_from_the_previous_version_and_says_nothing_about_this_machine() {
            let (site, target, app) = (Site::start(), installed(), app());
            site.publish("1.0.1", "good.sig", &site.file_url(), fixture(FILE));
            let update = check(app.handle(), &source(&site, &target))
                .await
                .unwrap()
                .expect("1.0.1 is newer than the mock app's 0.1.0");
            assert_eq!(
                (update.current_version.as_str(), update.version.as_str()),
                ("0.1.0", "1.0.1")
            );
            // Checking downloads nothing.
            assert_eq!(site.requests(&format!("/downloads/v1.0.1/{FILE}")), 0);
            assert_eq!(std::fs::read(&target.path).unwrap(), OLD);
            install(&update).await.unwrap();
            assert_eq!(std::fs::read(&target.path).unwrap(), fixture(FILE));

            // The manifest request is the same for everyone: a plain GET with no
            // query, cookie, or word about the version or system.
            let hits = site.hits.lock().unwrap();
            let manifest = hits
                .iter()
                .find(|h| h.starts_with("GET /downloads/latest.json "))
                .unwrap()
                .to_lowercase();
            for word in [
                "cookie",
                "0.1.0",
                "linux",
                "x86_64",
                "appimage",
                "?",
                "referer",
                "authorization",
            ] {
                assert!(!manifest.contains(word), "{word} in {manifest}");
            }
        }

        #[tokio::test(flavor = "multi_thread")]
        async fn refuses_a_downgrade_and_the_same_version() {
            let (site, target, app) = (Site::start(), installed(), app());
            for version in ["0.0.9", "0.1.0"] {
                site.publish(version, "good.sig", &site.file_url(), fixture(FILE));
                assert!(
                    check(app.handle(), &source(&site, &target))
                        .await
                        .unwrap()
                        .is_none(),
                    "{version}"
                );
            }
            assert_eq!(site.requests(&format!("/downloads/v1.0.1/{FILE}")), 0);
            assert_eq!(std::fs::read(&target.path).unwrap(), OLD);
        }

        #[tokio::test(flavor = "multi_thread")]
        async fn refuses_a_bad_signature_a_truncated_file_and_a_signature_for_another_version() {
            let whole = fixture(FILE);
            let mut changed = whole.clone();
            changed[10] ^= 1;
            let cases: [(&str, &str, Vec<u8>, &str); 4] = [
                (
                    "another key",
                    "other-key.sig",
                    whole.clone(),
                    "signature did not verify",
                ),
                (
                    "a truncated file",
                    "good.sig",
                    whole[..whole.len() - 7].to_vec(),
                    "signature did not verify",
                ),
                (
                    "a changed file",
                    "good.sig",
                    changed,
                    "signature did not verify",
                ),
                // An older, validly signed installer offered under a new number.
                (
                    "signed for 1.0.0",
                    "signed-for-1.0.0.sig",
                    whole.clone(),
                    "signed for another version",
                ),
            ];
            for (what, sig, file, message) in cases {
                let (site, target, app) = (Site::start(), installed(), app());
                site.publish("1.0.1", sig, &site.file_url(), file);
                let update = check(app.handle(), &source(&site, &target))
                    .await
                    .unwrap()
                    .expect(what);
                let err = install(&update).await.expect_err(what);
                assert!(err.contains(message), "{what}: {err}");
                assert_eq!(std::fs::read(&target.path).unwrap(), OLD, "{what}");
            }
        }

        // DOWNLOADS_UPSTREAM sends installers on with a 302; a hop to plain
        // http is not taken.
        #[tokio::test(flavor = "multi_thread")]
        async fn does_not_follow_a_redirect_to_http() {
            let (site, elsewhere, target, app) = (Site::start(), Site::start(), installed(), app());
            site.publish("1.0.1", "good.sig", &site.file_url(), fixture(FILE));
            elsewhere.put(&format!("/downloads/v1.0.1/{FILE}"), fixture(FILE));
            let mut hop = REDIRECT.to_vec();
            hop.extend_from_slice(elsewhere.file_url().as_bytes());
            site.put(&format!("/downloads/v1.0.1/{FILE}"), hop);
            let update = check(app.handle(), &source(&site, &target))
                .await
                .unwrap()
                .expect("1.0.1 is offered");
            install(&update).await.expect_err("the 302 is not followed");
            assert_eq!(site.requests(&format!("/downloads/v1.0.1/{FILE}")), 1);
            assert_eq!(elsewhere.requests(&format!("/downloads/v1.0.1/{FILE}")), 0);
            assert_eq!(std::fs::read(&target.path).unwrap(), OLD);
        }

        #[tokio::test(flavor = "multi_thread")]
        async fn a_manifest_that_points_elsewhere_downloads_nothing() {
            let (site, elsewhere, target, app) = (Site::start(), Site::start(), installed(), app());
            elsewhere.put(&format!("/downloads/v1.0.1/{FILE}"), fixture(FILE));
            for url in [
                elsewhere.file_url(),
                format!("{}/downloads/v1.0.0/{FILE}", site.origin),
                format!("{}/other/{FILE}", site.origin),
            ] {
                site.publish("1.0.1", "good.sig", &url, fixture(FILE));
                let err = check(app.handle(), &source(&site, &target))
                    .await
                    .map(|u| u.map(|u| u.version))
                    .expect_err(&url);
                assert!(err.contains("points somewhere it should not"), "{err}");
            }
            assert_eq!(elsewhere.hits.lock().unwrap().len(), 0);
            assert_eq!(site.requests(&format!("/downloads/v1.0.1/{FILE}")), 0);
            assert_eq!(std::fs::read(&target.path).unwrap(), OLD);
        }

        /// A SOCKS5 proxy that records what it is asked to reach, then hangs up.
        /// Returns its address and the record: (user, password, target).
        #[allow(clippy::type_complexity)]
        fn fake_tor() -> (SocketAddr, Arc<Mutex<Vec<(String, String, String)>>>) {
            let listener = TcpListener::bind("127.0.0.1:0").unwrap();
            let addr = listener.local_addr().unwrap();
            let seen: Arc<Mutex<Vec<(String, String, String)>>> = Arc::default();
            let record = seen.clone();
            std::thread::spawn(move || {
                for stream in listener.incoming() {
                    let Ok(mut s) = stream else { continue };
                    let mut read = |n: usize| {
                        let mut b = vec![0u8; n];
                        s.read_exact(&mut b).map(|()| b)
                    };
                    let exchange = (|| -> std::io::Result<(String, String, String)> {
                        let methods = read(2)?[1] as usize;
                        read(methods)?;
                        Ok((String::new(), String::new(), String::new()))
                    })();
                    if exchange.is_err() {
                        continue;
                    }
                    // Username and password (method 2), then the request.
                    let _ = s.write_all(&[5, 2]);
                    let mut read = |n: usize| {
                        let mut b = vec![0u8; n];
                        s.read_exact(&mut b).map(|()| b)
                    };
                    let auth = (|| -> std::io::Result<(String, String)> {
                        let ulen = read(2)?[1] as usize;
                        let user = String::from_utf8_lossy(&read(ulen)?).into_owned();
                        let plen = read(1)?[0] as usize;
                        let pass = String::from_utf8_lossy(&read(plen)?).into_owned();
                        Ok((user, pass))
                    })();
                    let Ok((user, pass)) = auth else { continue };
                    let _ = s.write_all(&[1, 0]);
                    let mut read = |n: usize| {
                        let mut b = vec![0u8; n];
                        s.read_exact(&mut b).map(|()| b)
                    };
                    let target = (|| -> std::io::Result<String> {
                        let head = read(4)?;
                        Ok(match head[3] {
                            // A name: the proxy resolves it.
                            3 => {
                                let len = read(1)?[0] as usize;
                                let name = String::from_utf8_lossy(&read(len)?).into_owned();
                                let port = read(2)?;
                                format!("name {name}:{}", u16::from_be_bytes([port[0], port[1]]))
                            }
                            // An address: the name was resolved on this machine.
                            _ => "address".to_owned(),
                        })
                    })();
                    if let Ok(target) = target {
                        record.lock().unwrap().push((user, pass, target));
                    }
                    // 5 = connection refused.
                    let _ = s.write_all(&[5, 5, 0, 1, 0, 0, 0, 0, 0, 0]);
                }
            });
            (addr, seen)
        }

        #[tokio::test(flavor = "multi_thread")]
        async fn tor_mode_names_the_site_to_the_proxy_and_never_resolves_it_here() {
            let app = app();
            let (socks, seen) = fake_tor();
            for (onion, want) in [
                (None, "name darkp2p.com:443".to_owned()),
                (Some(ONION), format!("name {ONION}:80")),
            ] {
                let source = Source {
                    manifest: manifest_url(true, onion).unwrap(),
                    pubkey: b64(&fixture("updater.pub")),
                    route: Route::Tor {
                        socks,
                        isolation: "0123abcd".to_owned(),
                    },
                    test_target: None,
                };
                let err = check(app.handle(), &source)
                    .await
                    .map(|u| u.map(|u| u.version))
                    .expect_err("the proxy refuses");
                assert_eq!(err, "The update server could not be reached.");
                let got = seen
                    .lock()
                    .unwrap()
                    .last()
                    .cloned()
                    .expect("the proxy was asked");
                assert_eq!(got, ("update".to_owned(), "0123abcd".to_owned(), want));
            }
        }
    }

    #[test]
    fn the_plugin_is_configured_to_require_the_signed_version() {
        let conf: serde_json::Value =
            serde_json::from_str(include_str!("../tauri.conf.json")).unwrap();
        let u = &conf["plugins"]["updater"];
        assert_eq!(u["requireSignedVersion"], true);
        assert!(u.get("allowDowngrades").is_none());
        // No endpoint or key in the file: update.rs supplies both.
        assert_eq!(u["endpoints"], serde_json::json!([]));
        assert_eq!(u["pubkey"], "");
    }
}
