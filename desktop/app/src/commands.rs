//! The commands the window may call (`command_names::COMMANDS`). Each
//! checks what it is given: the window is local, but its input is typed or
//! pasted by the user and may come from anywhere.

use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::Ordering;

use os_integration::claims::{StoredClaim, Tier};
use os_integration::deeplink;
use os_integration::keychain::KeychainError;
use protocol::link::RoomLink;
use serde::{Deserialize, Serialize};
use tauri::State;
use tauri_plugin_dialog::DialogExt;
use tauri_plugin_opener::OpenerExt;

use crate::pro::{self, CheckoutResult};
use crate::session::{self, Command, Network, RoomView, SessionHandle};
use crate::settings::Settings;
use crate::state::{AppState, JoinView, KeychainStatus, now_ms};

type St<'a> = State<'a, Arc<AppState>>;

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ClaimView {
    pub tier: String,
    pub started_at: u64,
    pub note: Option<&'static str>,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AppView {
    pub version: &'static str,
    pub settings: Settings,
    pub download_dir: PathBuf,
    pub room: Option<RoomView>,
    pub pending_join: Option<JoinView>,
    pub pending_send: usize,
    pub has_token: bool,
    pub keychain: KeychainStatus,
    pub claim: Option<ClaimView>,
    pub file_manager: bool,
    pub tray: bool,
    /// Whether this build can update itself (it has the updater key).
    pub updates: bool,
    /// The newer version the last check found, also when the window missed
    /// the `update` event the startup check sent.
    pub available_update: Option<String>,
}

#[tauri::command]
pub async fn get_state(state: St<'_>) -> Result<AppView, String> {
    let server = state.inner.lock().await.settings.server.clone();
    let has_token = state.token(&server).await.is_some();
    let claim = state.saved_claim().await;
    let file_manager = tokio::task::spawn_blocking(os_integration::shell::installed)
        .await
        .unwrap_or(false);
    let available_update = state
        .update
        .lock()
        .await
        .as_ref()
        .map(|u| u.version.clone());
    let inner = state.inner.lock().await;
    Ok(AppView {
        version: env!("CARGO_PKG_VERSION"),
        settings: inner.settings.clone(),
        download_dir: inner
            .settings
            .download_dir
            .clone()
            .unwrap_or_else(|| state.default_download.clone()),
        room: if inner.session.is_some() {
            state.ui().last_room()
        } else {
            None
        },
        pending_join: inner.join_view(),
        pending_send: inner.pending_send.len(),
        has_token,
        keychain: inner.keychain,
        claim: claim.map(|c: StoredClaim| ClaimView {
            tier: c
                .claim
                .order_id
                .split(':')
                .next()
                .unwrap_or_default()
                .to_owned(),
            started_at: c.claim.started_at_ms,
            note: inner.claim_note,
        }),
        file_manager,
        tray: state.tray.load(Ordering::Relaxed),
        updates: crate::update::available(),
        available_update,
    })
}

/// A new room on the configured server.
#[tauri::command]
pub async fn new_room(state: St<'_>) -> Result<(), String> {
    let server = state.inner.lock().await.settings.server.clone();
    let mut id = [0u8; 16];
    let mut key = [0u8; 32];
    getrandom::fill(&mut id)
        .and(getrandom::fill(&mut key))
        .map_err(|_| "The system random generator failed.".to_owned())?;
    let link = RoomLink::generate(&server, id, key).ok_or("The server setting is not usable.")?;
    state.enter_room(link).await
}

/// A pasted link: held until the user answers. Returns what to ask about.
#[tauri::command]
pub async fn open_link(state: St<'_>, text: String) -> Result<JoinView, String> {
    let request = deeplink::parse_link(&text).ok_or("That is not a darkp2p room link.")?;
    Ok(state.inner.lock().await.hold_join(request))
}

/// Yes or no to the waiting join (from a paste or a `darkp2p://` link) the
/// window showed as `id`. An answer to a join another link has replaced
/// since is refused, and the newer one keeps waiting.
#[tauri::command]
pub async fn answer_join(state: St<'_>, accept: bool, id: u64) -> Result<(), String> {
    let request = {
        let mut inner = state.inner.lock().await;
        let request = inner.take_join(id);
        if request.is_none() && inner.pending_join.is_some() {
            return Err("Another link arrived: answer the question shown now.".into());
        }
        request
    };
    match (accept, request) {
        (true, Some(r)) => state.enter_room(r.into_link()).await,
        _ => Ok(()),
    }
}

#[tauri::command]
pub async fn leave_room(state: St<'_>) -> Result<(), String> {
    state.leave_room().await;
    Ok(())
}

#[tauri::command]
pub async fn pick_files(state: St<'_>) -> Result<(), String> {
    let (tx, rx) = tokio::sync::oneshot::channel();
    state.handle.dialog().file().pick_files(move |files| {
        let _ = tx.send(files);
    });
    let paths: Vec<PathBuf> = rx
        .await
        .ok()
        .flatten()
        .unwrap_or_default()
        .into_iter()
        .filter_map(|f| f.into_path().ok())
        .collect();
    if !paths.is_empty() {
        state.send_paths(paths).await;
    }
    Ok(())
}

#[tauri::command]
pub async fn pick_folder(state: St<'_>) -> Result<(), String> {
    let (tx, rx) = tokio::sync::oneshot::channel();
    state.handle.dialog().file().pick_folder(move |folder| {
        let _ = tx.send(folder);
    });
    if let Some(path) = rx.await.ok().flatten().and_then(|f| f.into_path().ok()) {
        state.send_paths(vec![path]).await;
    }
    Ok(())
}

/// Queues `command` for the room's session, waiting for room in the queue
/// rather than dropping it (the state lock is not held meanwhile).
async fn to_session(state: &AppState, command: Command) -> Result<(), String> {
    let tx = state
        .inner
        .lock()
        .await
        .session
        .as_ref()
        .map(SessionHandle::sender)
        .ok_or("Not in a room.")?;
    tx.send(command)
        .await
        .map_err(|_| "The room has closed.".to_owned())
}

#[tauri::command]
pub async fn cancel_send(state: St<'_>) -> Result<(), String> {
    to_session(&state, Command::CancelSend).await
}

#[tauri::command]
pub async fn clear_queue(state: St<'_>) -> Result<(), String> {
    state.inner.lock().await.pending_send.clear();
    // Queued without dropping: it fails only when there is no session, and
    // then there is no queue to clear either.
    match to_session(&state, Command::ClearQueue).await {
        Ok(()) | Err(_) => Ok(()),
    }
}

#[tauri::command]
pub async fn cancel_receive(state: St<'_>) -> Result<(), String> {
    to_session(&state, Command::CancelReceive).await
}

/// Returns the message's local ID, which later chat events name.
#[tauri::command]
pub async fn send_chat(state: St<'_>, text: String) -> Result<u64, String> {
    if text.len() > session::MAX_CHAT_INPUT {
        return Err("The message is too long.".into());
    }
    let local_id = state.next_chat_id();
    to_session(&state, Command::Chat { local_id, text }).await?;
    Ok(local_id)
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Privacy {
    pub hide_ip: bool,
    pub force_relay: bool,
    pub tor: bool,
}

#[tauri::command]
pub async fn set_privacy(state: St<'_>, privacy: Privacy) -> Result<(), String> {
    let (tx, command) = {
        let mut inner = state.inner.lock().await;
        let s = &mut inner.settings;
        s.hide_ip = privacy.hide_ip;
        s.force_relay = privacy.force_relay;
        s.tor = privacy.tor;
        let port = s.socks_port;
        let onion = state
            .ui()
            .last_room()
            .is_some_and(|r| protocol::link::is_onion_origin(&r.server));
        let command = Command::SetPrivacy {
            hide_ip: privacy.hide_ip,
            force_relay: privacy.force_relay,
            network: if privacy.tor || onion {
                Network::Tor(port.map(|p| std::net::SocketAddr::from(([127, 0, 0, 1], p))))
            } else {
                Network::Clearnet
            },
        };
        (inner.session.as_ref().map(SessionHandle::sender), command)
    };
    state.save_settings().await;
    // One command, queued without dropping: the open room never keeps
    // running with a switch the window shows as changed. It fails only when
    // the session has ended, and the next room starts from the settings.
    if let Some(tx) = tx {
        let _ = tx.send(command).await;
    }
    Ok(())
}

/// The settings the window changes besides privacy. A field left out is kept.
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SettingsPatch {
    pub extract: Option<bool>,
    pub notify: Option<bool>,
    pub notify_names: Option<bool>,
    /// 0 clears it (9050, then 9150).
    pub socks_port: Option<u16>,
    pub server: Option<String>,
    pub update_check: Option<bool>,
    pub update_asked: Option<bool>,
}

#[tauri::command]
pub async fn update_settings(state: St<'_>, patch: SettingsPatch) -> Result<Settings, String> {
    let (settings, extract) = {
        let mut inner = state.inner.lock().await;
        let mut s = inner.settings.clone();
        let mut extract = None;
        if let Some(v) = patch.extract {
            s.extract = v;
            extract = inner.session.as_ref().map(|h| (h.sender(), v));
        }
        if let Some(v) = patch.notify {
            s.notify = v;
        }
        if let Some(v) = patch.notify_names {
            s.notify_names = v;
        }
        if let Some(p) = patch.socks_port {
            s.socks_port = (p != 0).then_some(p);
        }
        if let Some(v) = patch.update_check {
            s.update_check = v;
        }
        if let Some(v) = patch.update_asked {
            s.update_asked = v;
        }
        if let Some(server) = patch.server {
            s.server = protocol::link::normalize_origin(server.trim())
                .ok_or("The server must be an https:// address (or an onion address).")?;
        }
        inner.settings = s.sanitized();
        (inner.settings.clone(), extract)
    };
    state.save_settings().await;
    if let Some((tx, v)) = extract {
        let _ = tx.send(Command::SetExtract(v)).await;
    }
    Ok(settings)
}

#[tauri::command]
pub async fn choose_download_dir(state: St<'_>) -> Result<Option<PathBuf>, String> {
    let (tx, rx) = tokio::sync::oneshot::channel();
    state.handle.dialog().file().pick_folder(move |folder| {
        let _ = tx.send(folder);
    });
    let Some(dir) = rx.await.ok().flatten().and_then(|f| f.into_path().ok()) else {
        return Ok(None);
    };
    let dir = storage::names::destination(&dir).map_err(|e| format!("Not a usable folder: {e}"))?;
    let tx = {
        let mut inner = state.inner.lock().await;
        inner.settings.download_dir = Some(dir.clone());
        inner.session.as_ref().map(SessionHandle::sender)
    };
    state.save_settings().await;
    // The open room saves its next files there too.
    if let Some(tx) = tx {
        let _ = tx.send(Command::SetDir(dir.clone())).await;
    }
    Ok(Some(dir))
}

#[tauri::command]
pub async fn open_download_dir(state: St<'_>) -> Result<(), String> {
    let dir = state
        .inner
        .lock()
        .await
        .settings
        .download_dir
        .clone()
        .unwrap_or_else(|| state.default_download.clone());
    state
        .handle
        .opener()
        .open_path(dir.to_string_lossy(), None::<&str>)
        .map_err(|_| "The folder could not be opened.".to_owned())
}

#[tauri::command]
pub async fn reconnect(state: St<'_>) -> Result<(), String> {
    to_session(&state, Command::Reconnect).await
}

#[tauri::command]
pub async fn resume_relay(state: St<'_>) -> Result<(), String> {
    to_session(&state, Command::ResumeRelay).await
}

/// The current room link as QR module rows (`1` dark), drawn by the window.
#[tauri::command]
pub async fn qr_code(state: St<'_>) -> Result<Vec<String>, String> {
    let room = state.ui().last_room().ok_or("Not in a room.")?;
    let qr = crate::qr::encode(&room.link).ok_or("The link is too long for a QR code.")?;
    Ok(qr
        .modules
        .iter()
        .map(|r| r.iter().map(|&m| if m { '1' } else { '0' }).collect())
        .collect())
}

fn keychain_message(e: KeychainError) -> String {
    e.to_string()
}

/// Saves a pasted token for the configured server. Err explains when it is
/// kept for this session only.
#[tauri::command]
pub async fn save_token(state: St<'_>, token: String) -> Result<(), String> {
    let token = token.trim().to_owned();
    if !os_integration::keychain::is_token(&token) {
        return Err("That does not look like a Pro token.".into());
    }
    let server = state.inner.lock().await.settings.server.clone();
    state
        .set_token(&server, &token)
        .await
        .map_err(keychain_message)
}

#[tauri::command]
pub async fn clear_token(state: St<'_>) -> Result<(), String> {
    let server = state.inner.lock().await.settings.server.clone();
    state.clear_token(&server).await.map_err(keychain_message)
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CheckoutView {
    /// The invoice opened in the default browser.
    pub opened: bool,
    /// Shown instead when it was not opened (Tor mode: open it in Tor Browser).
    pub url: Option<String>,
    /// The claim could not be saved: it lasts until the app closes.
    pub claim_not_saved: bool,
}

/// Why a checkout is refused while another waits for its payment.
const PAYMENT_WAITING: &str = "A checkout is already waiting for its payment. The app collects the token when it is paid, for up to 48 hours after the checkout; a new one can start once it is paid or that time has passed.";

#[tauri::command]
pub async fn pro_checkout(state: St<'_>, tier: String) -> Result<CheckoutView, String> {
    let tier = Tier::from_name(&tier).ok_or("Unknown tier.")?;
    // One claim is kept, and the server's token can only be collected with
    // it: a new checkout would replace a waiting one whose invoice may still
    // be paid. Refused until that one is paid or expires.
    let _one_at_a_time = state.checkout.lock().await;
    if state.saved_claim().await.is_some() {
        return Err(PAYMENT_WAITING.into());
    }
    let server = state.inner.lock().await.settings.server.clone();
    let profile = state.api_profile(&server).await?;
    let result = pro::checkout(&server, &profile, tier, now_ms())
        .await
        .map_err(|_| "The server could not be reached.".to_owned())?;
    let (invoice_url, claim) = match result {
        CheckoutResult::Created { invoice_url, claim } => (invoice_url, claim),
        CheckoutResult::Disabled => return Err("This server does not sell Pro.".into()),
        CheckoutResult::RateLimited => {
            return Err("Too many checkouts: try again in a minute.".into());
        }
        CheckoutResult::Unavailable => return Err("Checkout is unavailable right now.".into()),
    };
    // Saved before the invoice opens: closing the app while paying loses nothing.
    let saved = state
        .start_claim(StoredClaim::started(server.clone(), claim))
        .await;
    // In Tor mode the invoice is not opened in the clearnet browser. Read
    // now, not before the checkout: Tor may have been turned on meanwhile.
    let tor = state.inner.lock().await.settings.tor || protocol::link::is_onion_origin(&server);
    let opened = !tor
        && state
            .handle
            .opener()
            .open_url(invoice_url.clone(), None::<&str>)
            .is_ok();
    Ok(CheckoutView {
        opened,
        url: (!opened).then_some(invoice_url),
        claim_not_saved: saved.is_err(),
    })
}

/// Adds or removes "Send with darkp2p" in the file manager.
#[tauri::command]
pub async fn set_file_manager(enabled: bool) -> Result<bool, String> {
    let exe = std::env::current_exe().map_err(|e| e.to_string())?;
    tokio::task::spawn_blocking(move || {
        if enabled {
            os_integration::shell::install(&exe)
        } else {
            os_integration::shell::uninstall()
        }
        .map_err(|e| format!("The file manager entries could not be changed: {e}"))?;
        Ok(os_integration::shell::installed())
    })
    .await
    .map_err(|e| e.to_string())?
}

/// What a check found. The version comes from the unsigned list: it is what
/// the server offers, and is only proven when the installer's signature,
/// which names it, has been verified.
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct UpdateView {
    /// None: this is the newest version.
    pub version: Option<String>,
}

/// Looks for a newer version, through Tor when Tor mode is on. Nothing is
/// downloaded.
pub async fn find_update(state: &AppState) -> Result<UpdateView, String> {
    let _one = state.updating.lock().await;
    let found = look_for_update(state).await?;
    let version = found.as_ref().map(|u| u.version.clone());
    *state.update.lock().await = found;
    Ok(UpdateView { version })
}

/// The newest version the site offers now, if it is newer than this one.
async fn look_for_update(state: &AppState) -> Result<Option<tauri_plugin_updater::Update>, String> {
    let (tor, port) = {
        let inner = state.inner.lock().await;
        (inner.settings.tor, inner.settings.socks_port)
    };
    let route = if tor {
        let network = Network::Tor(port.map(|p| std::net::SocketAddr::from(([127, 0, 0, 1], p))));
        match crate::session::profile(network).await? {
            transport::NetworkProfile::Tor { socks, isolation } => crate::update::Route::Tor {
                socks,
                isolation: isolation.unwrap_or_default(),
            },
            // Tor mode never falls back to a direct request.
            transport::NetworkProfile::Clearnet => {
                return Err("Tor is on, but no Tor proxy was found.".to_owned());
            }
        }
    } else {
        crate::update::Route::Direct
    };
    let source = crate::update::Source::for_build(route)?;
    crate::update::check(&state.handle, &source).await
}

#[tauri::command]
pub async fn check_update(state: St<'_>) -> Result<UpdateView, String> {
    find_update(&state).await
}

/// Installs the version the user was shown: asks the site again first (the
/// file a check found earlier may have been pruned since), then downloads it,
/// verifies its signature and starts its installer. If the site now offers
/// another version, that one is shown instead and nothing is installed. Not
/// while a room is open, and no room opens until it is done: on Windows the
/// app exits when the installer starts.
#[tauri::command]
pub async fn install_update(state: St<'_>) -> Result<(), String> {
    let _one = state.updating.lock().await;
    let Some(shown) = state
        .update
        .lock()
        .await
        .as_ref()
        .map(|u| u.version.clone())
    else {
        return Err("Check for updates first.".to_owned());
    };
    state.installing.store(true, Ordering::SeqCst);
    let result = install_checked(&state, &shown).await;
    state.installing.store(false, Ordering::SeqCst);
    result
}

async fn install_checked(state: &AppState, shown: &str) -> Result<(), String> {
    if state.inner.lock().await.session.is_some() {
        return Err("Leave the room first: installing an update restarts the app.".to_owned());
    }
    let found = look_for_update(state).await?;
    let now = found.as_ref().map(|u| u.version.clone());
    if now.as_deref() != Some(shown) {
        *state.update.lock().await = found;
        return Err(match now {
            Some(v) => format!("darkp2p {v} is available now instead of {shown}. Install {v}?"),
            None => "That update is no longer offered.".to_owned(),
        });
    }
    let Some(update) = found else {
        return Err("That update is no longer offered.".to_owned());
    };
    crate::update::install(&update).await?;
    state.update.lock().await.take();
    Ok(())
}
