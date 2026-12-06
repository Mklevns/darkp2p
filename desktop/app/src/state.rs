//! The app's state: the settings, the room (one at a time), a join waiting
//! for the user's yes, files waiting for a room, the token and the claim.
//! Session events go to the window as Tauri events, and to native
//! notifications while the window is hidden or in the background.

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use os_integration::claims::{self, Due, Outcome, StoredClaim};
use os_integration::deeplink::{JoinRequest, Launch};
use os_integration::inhibit::{Inhibitor, SystemBackend};
use os_integration::keychain::{Keychain, KeychainError, SystemKeychain};
use os_integration::notify::{self, Alert};
use protocol::link::RoomLink;
use serde::Serialize;
use tauri::{AppHandle, Emitter, Manager};
use tokio::sync::Notify;

use crate::session::{self, ChatView, Command, Network, RoomView, SessionHandle, Ui};
use crate::settings::Settings;
use crate::wording::LogLine;

/// Tokens kept for this session only, when there is no keychain.
const MAX_MEMORY_TOKENS: usize = 8;
/// Files waiting for a room, at most.
pub const MAX_PENDING_SEND: usize = session::MAX_QUEUE;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum KeychainStatus {
    Unknown,
    Available,
    Unavailable,
}

pub struct Inner {
    pub settings: Settings,
    pub session: Option<SessionHandle>,
    /// The join waiting for the user's answer, with the number the window
    /// answers by: a link that arrives meanwhile replaces it, and an answer
    /// to the one it replaced is refused.
    pub pending_join: Option<(u64, JoinRequest)>,
    join_seq: u64,
    pub pending_send: Vec<PathBuf>,
    memory_tokens: BTreeMap<String, String>,
    memory_claim: Option<StoredClaim>,
    pub keychain: KeychainStatus,
    pub claim_note: Option<&'static str>,
}

/// A join waiting for the user's answer, as the window shows it.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct JoinView {
    pub id: u64,
    pub server: String,
}

impl Inner {
    /// Holds `request` for the user's answer, replacing any other.
    pub fn hold_join(&mut self, request: JoinRequest) -> JoinView {
        self.join_seq += 1;
        let view = JoinView {
            id: self.join_seq,
            server: request.server().to_owned(),
        };
        self.pending_join = Some((view.id, request));
        view
    }

    pub fn join_view(&self) -> Option<JoinView> {
        self.pending_join.as_ref().map(|(id, r)| JoinView {
            id: *id,
            server: r.server().to_owned(),
        })
    }

    /// The waiting join, taken if `id` is the one the window showed.
    pub fn take_join(&mut self, id: u64) -> Option<JoinRequest> {
        match &self.pending_join {
            Some((held, _)) if *held == id => self.pending_join.take().map(|(_, r)| r),
            _ => None,
        }
    }
}

impl std::fmt::Debug for Inner {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Inner")
            .field("settings", &self.settings)
            .field("in_room", &self.session.is_some())
            .field("pending_send", &self.pending_send.len())
            .finish_non_exhaustive()
    }
}

/// The session's command queue, if its room is on `origin`: a token is only
/// ever handed to a room on the server it belongs to.
fn room_on(inner: &Inner, origin: &str) -> Option<tokio::sync::mpsc::Sender<Command>> {
    inner
        .session
        .as_ref()
        .filter(|s| s.origin() == origin)
        .map(SessionHandle::sender)
}

pub struct AppState {
    pub handle: AppHandle,
    pub config_dir: PathBuf,
    pub default_download: PathBuf,
    pub inner: tokio::sync::Mutex<Inner>,
    keychain: Arc<Keychain<SystemKeychain>>,
    ui: Arc<WindowUi>,
    claim_wake: Notify,
    /// Held for a whole checkout: two clicks cannot both start one.
    pub checkout: tokio::sync::Mutex<()>,
    pub tray: AtomicBool,
    chat_ids: AtomicU64,
    /// The newer version the last check found, until it is installed.
    pub update: tokio::sync::Mutex<Option<tauri_plugin_updater::Update>>,
    /// Held for a whole check or install: one at a time.
    pub updating: tokio::sync::Mutex<()>,
    /// Set for a whole install: no room opens meanwhile. Set before the
    /// install looks for a session, and read by `enter_room` under the same
    /// lock it sets the session under, so neither can slip past the other.
    pub installing: AtomicBool,
}

impl std::fmt::Debug for AppState {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("AppState")
    }
}

pub fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| u64::try_from(d.as_millis()).unwrap_or(u64::MAX))
}

/// The events and notifications of the room, for the window.
pub struct WindowUi {
    handle: AppHandle,
    /// `(notify, notify_names)`, copied from the settings.
    notify: Mutex<(bool, bool)>,
    inhibitor: Arc<Mutex<Inhibitor<SystemBackend>>>,
    last_room: Mutex<Option<RoomView>>,
    busy: AtomicBool,
}

impl WindowUi {
    fn window_in_front(&self) -> bool {
        self.handle
            .get_webview_window("main")
            .is_some_and(|w| w.is_visible().unwrap_or(false) && w.is_focused().unwrap_or(false))
    }

    pub fn last_room(&self) -> Option<RoomView> {
        self.last_room.lock().ok().and_then(|r| r.clone())
    }

    pub fn clear_room(&self) {
        if let Ok(mut r) = self.last_room.lock() {
            *r = None;
        }
        let _ = self.handle.emit("room", Option::<RoomView>::None);
    }

    /// A transfer runs.
    pub fn is_busy(&self) -> bool {
        self.busy.load(Ordering::Relaxed)
    }

    pub fn set_notify(&self, notify: bool, names: bool) {
        if let Ok(mut n) = self.notify.lock() {
            *n = (notify, names);
        }
    }

    pub fn show_alert(&self, alert: &Alert) {
        let (on, names) = self.notify.lock().map_or((false, false), |n| *n);
        if !on || self.window_in_front() {
            return;
        }
        use tauri_plugin_notification::NotificationExt;
        let text = notify::text(alert, names);
        let _ = self
            .handle
            .notification()
            .builder()
            .title(text.title)
            .body(text.body)
            .show();
    }

    pub fn log_line(&self, text: impl Into<String>, class: &'static str) {
        let _ = self.handle.emit(
            "log",
            LogLine {
                text: text.into(),
                class,
            },
        );
    }
}

impl Ui for WindowUi {
    fn room(&self, view: &RoomView) {
        if let Ok(mut r) = self.last_room.lock() {
            *r = Some(view.clone());
        }
        let _ = self.handle.emit("room", Some(view));
    }

    fn log(&self, line: LogLine) {
        let _ = self.handle.emit("log", line);
    }

    fn chat(&self, event: ChatView) {
        let _ = self.handle.emit("chat", event);
    }

    fn alert(&self, alert: Alert) {
        self.show_alert(&alert);
    }

    fn busy(&self, active: bool) {
        self.busy.store(active, Ordering::Relaxed);
        let inhibitor = self.inhibitor.clone();
        let handle = self.handle.clone();
        // Taking the lock may wait on D-Bus: not on the session's thread.
        tokio::task::spawn_blocking(move || {
            let failed = inhibitor
                .lock()
                .map(|mut i| i.set_active(active).is_err())
                .unwrap_or(true);
            if failed && active {
                let _ = handle.emit(
                    "log",
                    LogLine {
                        text:
                            "Could not keep the computer awake: it may sleep during the transfer."
                                .into(),
                        class: "err",
                    },
                );
            }
        });
        crate::tray::set_busy(&self.handle, active);
    }
}

impl AppState {
    pub fn new(handle: AppHandle, config_dir: PathBuf, default_download: PathBuf) -> Self {
        let settings = Settings::load(&config_dir);
        let ui = Arc::new(WindowUi {
            handle: handle.clone(),
            notify: Mutex::new((settings.notify, settings.notify_names)),
            inhibitor: Arc::new(Mutex::new(Inhibitor::new(SystemBackend))),
            last_room: Mutex::new(None),
            busy: AtomicBool::new(false),
        });
        Self {
            handle,
            config_dir,
            default_download,
            inner: tokio::sync::Mutex::new(Inner {
                settings,
                session: None,
                pending_join: None,
                join_seq: 0,
                pending_send: Vec::new(),
                memory_tokens: BTreeMap::new(),
                memory_claim: None,
                keychain: KeychainStatus::Unknown,
                claim_note: None,
            }),
            keychain: Arc::new(Keychain::new(SystemKeychain)),
            ui,
            claim_wake: Notify::new(),
            checkout: tokio::sync::Mutex::new(()),
            tray: AtomicBool::new(false),
            chat_ids: AtomicU64::new(1),
            update: tokio::sync::Mutex::new(None),
            updating: tokio::sync::Mutex::new(()),
            installing: AtomicBool::new(false),
        }
    }

    pub fn ui(&self) -> &Arc<WindowUi> {
        &self.ui
    }

    pub fn next_chat_id(&self) -> u64 {
        self.chat_ids.fetch_add(1, Ordering::Relaxed)
    }

    /// Runs a keychain call off the async threads and records whether a keychain exists.
    async fn keychain<T: Send + 'static>(
        &self,
        f: impl FnOnce(&Keychain<SystemKeychain>) -> Result<T, KeychainError> + Send + 'static,
    ) -> Result<T, KeychainError> {
        let k = self.keychain.clone();
        let r = tokio::task::spawn_blocking(move || f(&k))
            .await
            .unwrap_or(Err(KeychainError::Failed));
        let status = match &r {
            Ok(_) | Err(KeychainError::Failed) => KeychainStatus::Available,
            Err(KeychainError::Unavailable) => KeychainStatus::Unavailable,
        };
        self.inner.lock().await.keychain = status;
        r
    }

    pub async fn token(&self, origin: &str) -> Option<String> {
        let o = origin.to_owned();
        match self.keychain(move |k| k.token(&o)).await {
            Ok(t) => t,
            Err(_) => self.inner.lock().await.memory_tokens.get(origin).cloned(),
        }
    }

    /// Saves the token; without a keychain, for this session only (Err says so).
    pub async fn set_token(&self, origin: &str, token: &str) -> Result<(), KeychainError> {
        if !os_integration::keychain::is_token(token) {
            return Err(KeychainError::Failed);
        }
        let (o, t) = (origin.to_owned(), token.to_owned());
        let saved = self.keychain(move |k| k.set_token(&o, &t)).await;
        let mut inner = self.inner.lock().await;
        if saved.is_err() {
            if inner.memory_tokens.len() >= MAX_MEMORY_TOKENS
                && !inner.memory_tokens.contains_key(origin)
                && let Some(first) = inner.memory_tokens.keys().next().cloned()
            {
                inner.memory_tokens.remove(&first);
            }
            inner
                .memory_tokens
                .insert(origin.to_owned(), token.to_owned());
        }
        let tx = room_on(&inner, origin);
        drop(inner);
        if let Some(tx) = tx {
            let _ = tx.send(Command::SetToken(token.to_owned())).await;
        }
        saved
    }

    pub async fn clear_token(&self, origin: &str) -> Result<(), KeychainError> {
        let o = origin.to_owned();
        let r = self.keychain(move |k| k.clear_token(&o)).await;
        let mut inner = self.inner.lock().await;
        inner.memory_tokens.remove(origin);
        let tx = room_on(&inner, origin);
        drop(inner);
        if let Some(tx) = tx {
            let _ = tx.send(Command::SetToken(String::new())).await;
        }
        r
    }

    pub async fn saved_claim(&self) -> Option<StoredClaim> {
        match self.keychain(|k| k.pending_claim()).await {
            Ok(Some(c)) => Some(c),
            _ => self.inner.lock().await.memory_claim.clone(),
        }
    }

    async fn store_claim(&self, claim: Option<StoredClaim>) {
        let c = claim.clone();
        let saved = self
            .keychain(move |k| k.set_pending_claim(c.as_ref()))
            .await;
        let mut inner = self.inner.lock().await;
        inner.memory_claim = if saved.is_ok() { None } else { claim };
    }

    /// A new checkout's claim: kept and polled from now on.
    pub async fn start_claim(&self, claim: StoredClaim) -> Result<(), KeychainError> {
        let c = claim.clone();
        let saved = self.keychain(move |k| k.set_pending_claim(Some(&c))).await;
        let mut inner = self.inner.lock().await;
        inner.memory_claim = if saved.is_ok() { None } else { Some(claim) };
        inner.claim_note = Some("Waiting for the payment.");
        drop(inner);
        self.claim_wake.notify_one();
        saved
    }

    /// Joins `link`, leaving the current room first.
    pub async fn enter_room(&self, link: RoomLink) -> Result<(), String> {
        let token = self.token(&link.origin).await.unwrap_or_default();
        let mut inner = self.inner.lock().await;
        if let Some(old) = inner.session.take() {
            drop(inner);
            old.leave().await;
            self.ui.clear_room();
            inner = self.inner.lock().await;
        }
        if self.installing.load(Ordering::SeqCst) {
            return Err("An update is being installed: open the room when it is done.".to_owned());
        }
        let s = &inner.settings;
        let dir = s
            .download_dir
            .clone()
            .unwrap_or_else(|| self.default_download.clone());
        std::fs::create_dir_all(&dir).map_err(|e| format!("The download folder: {e}"))?;
        let dir = storage::names::destination(&dir)
            .map_err(|e| format!("The download folder is not usable: {e}"))?;
        let network = if s.tor || link.is_onion() {
            Network::Tor(
                s.socks_port
                    .map(|p| std::net::SocketAddr::from(([127, 0, 0, 1], p))),
            )
        } else {
            Network::Clearnet
        };
        let handle = session::start(
            session::Config {
                link,
                dir,
                extract: s.extract,
                hide_ip: s.hide_ip,
                force_relay: s.force_relay,
                network,
                token,
            },
            self.ui.clone(),
        );
        let waiting = std::mem::take(&mut inner.pending_send);
        if !waiting.is_empty() {
            handle.send(Command::Send(waiting));
        }
        inner.session = Some(handle);
        Ok(())
    }

    pub async fn leave_room(&self) {
        let session = self.inner.lock().await.session.take();
        if let Some(s) = session {
            s.leave().await;
        }
        self.ui.clear_room();
    }

    /// Files from the file manager, the picker or a drop.
    pub async fn send_paths(&self, paths: Vec<PathBuf>) {
        let mut inner = self.inner.lock().await;
        match inner.session.as_ref().map(SessionHandle::sender) {
            Some(tx) => {
                drop(inner);
                // Waits for room in the queue rather than dropping the files.
                if tx.send(Command::Send(paths)).await.is_err() {
                    self.ui.log_line("The room has closed.", "err");
                }
            }
            None => {
                let room = MAX_PENDING_SEND.saturating_sub(inner.pending_send.len());
                let n = paths.len().min(room);
                inner.pending_send.extend(paths.into_iter().take(n));
                let _ = self.handle.emit("pending-send", inner.pending_send.len());
            }
        }
    }

    /// What a launch, a second launch or a deep link asked for.
    pub async fn launch(&self, launch: Launch) {
        match launch {
            Launch::Show => {}
            Launch::Join(request) => {
                let view = self.inner.lock().await.hold_join(request);
                let _ = self.handle.emit("join-request", view);
            }
            Launch::Send(paths) => self.send_paths(paths).await,
        }
        crate::tray::show_window(&self.handle);
    }

    pub async fn save_settings(&self) {
        let inner = self.inner.lock().await;
        self.ui
            .set_notify(inner.settings.notify, inner.settings.notify_names);
        if inner.settings.save(&self.config_dir).is_err() {
            self.ui.log_line("The settings could not be saved.", "err");
        }
    }

    /// The network for requests to `origin` outside a room (checkout, claim).
    pub async fn api_profile(&self, origin: &str) -> Result<transport::NetworkProfile, String> {
        let (tor, port) = {
            let inner = self.inner.lock().await;
            (inner.settings.tor, inner.settings.socks_port)
        };
        if !tor && !protocol::link::is_onion_origin(origin) {
            return Ok(transport::NetworkProfile::Clearnet);
        }
        let socks = match port {
            Some(p) => std::net::SocketAddr::from(([127, 0, 0, 1], p)),
            None => transport::socks::detect_tor()
                .await
                .ok_or("No Tor proxy answers on 127.0.0.1:9050 or 9150.")?,
        };
        Ok(transport::NetworkProfile::Tor {
            socks,
            isolation: None,
        })
    }

    /// Asks for the claimed token on the schedule, for as long as the app runs.
    pub async fn claim_poller(self: Arc<Self>) {
        let mut told_partial = false;
        // Whatever the keychain does, at most one request per interval.
        let mut not_before: Option<std::time::Instant> = None;
        loop {
            let Some(claim) = self.saved_claim().await else {
                self.claim_wake.notified().await;
                continue;
            };
            match claims::due(&claim, now_ms()) {
                Due::Expired => {
                    self.store_claim(None).await;
                    self.inner.lock().await.claim_note = None;
                    self.ui.show_alert(&Alert::ProExpired);
                    self.ui.log_line(
                        "No Pro token was issued within 48 hours of the checkout.",
                        "err",
                    );
                    let _ = self.handle.emit("claim", ());
                }
                Due::In(wait) => {
                    tokio::select! {
                        _ = tokio::time::sleep(wait.min(Duration::from_secs(3600))) => {}
                        _ = self.claim_wake.notified() => {}
                    }
                }
                Due::Now => {
                    if let Some(t) = not_before
                        && t > std::time::Instant::now()
                    {
                        tokio::time::sleep(t - std::time::Instant::now()).await;
                        continue;
                    }
                    not_before = Some(std::time::Instant::now() + claims::POLL_INTERVAL);
                    let reply = match self.api_profile(&claim.origin).await {
                        Ok(profile) => {
                            crate::pro::claim(&claim.origin, &profile, &claim.claim).await
                        }
                        Err(_) => None,
                    };
                    match claims::apply(claim, reply, now_ms(), told_partial) {
                        Outcome::Paid { origin, token } => {
                            let kept = self.set_token(&origin, &token).await;
                            self.store_claim(None).await;
                            self.inner.lock().await.claim_note = None;
                            self.ui.show_alert(&Alert::ProActive);
                            self.ui.log_line(
                                if kept.is_ok() {
                                    "Pro is active: the token was saved in the system keychain."
                                } else {
                                    "Pro is active for this session: no system keychain, so the token is not saved."
                                },
                                "ok",
                            );
                            let _ = self.handle.emit("claim", ());
                        }
                        Outcome::Wait {
                            claim,
                            tell_partial,
                        } => {
                            if tell_partial {
                                told_partial = true;
                                self.inner.lock().await.claim_note =
                                    Some("Less than the invoice amount arrived.");
                                self.ui.show_alert(&Alert::ProPartiallyPaid);
                                let _ = self.handle.emit("claim", ());
                            }
                            self.store_claim(Some(claim)).await;
                        }
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const FRAG: &str =
        "0123456789abcdef0123456789abcdef:AAECAwQFBgcICQoLDA0ODxAREhMUFRYXGBkaGxwdHh8";

    fn inner() -> Inner {
        Inner {
            settings: Settings::default(),
            session: None,
            pending_join: None,
            join_seq: 0,
            pending_send: Vec::new(),
            memory_tokens: BTreeMap::new(),
            memory_claim: None,
            keychain: KeychainStatus::Unknown,
            claim_note: None,
        }
    }

    /// A click meant for one link never joins the link that replaced it.
    #[test]
    fn an_answer_joins_only_the_link_it_was_shown() {
        let mut i = inner();
        let a = os_integration::deeplink::parse_link(&format!("https://a.example#{FRAG}")).unwrap();
        let b = os_integration::deeplink::parse_link(&format!("https://b.example#{FRAG}")).unwrap();
        let first = i.hold_join(a);
        let second = i.hold_join(b);
        assert_ne!(first.id, second.id);
        assert!(i.take_join(first.id).is_none());
        assert_eq!(i.join_view().unwrap().server, "https://b.example");
        let taken = i.take_join(second.id).unwrap();
        assert_eq!(taken.server(), "https://b.example");
        assert!(i.pending_join.is_none());
    }
}
