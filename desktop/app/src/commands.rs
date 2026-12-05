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
use crate::session::{self, Command, Network, RoomView};
use crate::settings::Settings;
use crate::state::{AppState, KeychainStatus, now_ms};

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
    pub pending_join: Option<String>,
    pub pending_send: usize,
    pub has_token: bool,
    pub keychain: KeychainStatus,
    pub claim: Option<ClaimView>,
    pub file_manager: bool,
    pub tray: bool,
}

#[tauri::command]
pub async fn get_state(state: St<'_>) -> Result<AppView, String> {
    let server = state.inner.lock().await.settings.server.clone();
    let has_token = state.token(&server).await.is_some();
    let claim = state.saved_claim().await;
    let file_manager = tokio::task::spawn_blocking(os_integration::shell::installed)
        .await
        .unwrap_or(false);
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
        pending_join: inner.pending_join.as_ref().map(|j| j.server().to_owned()),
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

/// A pasted link: held until the user answers. Returns the server to ask about.
#[tauri::command]
pub async fn open_link(state: St<'_>, text: String) -> Result<String, String> {
    let request = deeplink::parse_link(&text).ok_or("That is not a darkp2p room link.")?;
    let server = request.server().to_owned();
    state.inner.lock().await.pending_join = Some(request);
    Ok(server)
}

/// Yes or no to the waiting join (from a paste or a `darkp2p://` link).
#[tauri::command]
pub async fn answer_join(state: St<'_>, accept: bool) -> Result<(), String> {
    let request = state.inner.lock().await.pending_join.take();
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

async fn to_session(state: &AppState, command: Command) -> Result<(), String> {
    match &state.inner.lock().await.session {
        Some(s) if s.send(command) => Ok(()),
        Some(_) => Err("Busy: try again.".into()),
        None => Err("Not in a room.".into()),
    }
}

#[tauri::command]
pub async fn cancel_send(state: St<'_>) -> Result<(), String> {
    to_session(&state, Command::CancelSend).await
}

#[tauri::command]
pub async fn clear_queue(state: St<'_>) -> Result<(), String> {
    state.inner.lock().await.pending_send.clear();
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
    {
        let mut inner = state.inner.lock().await;
        let s = &mut inner.settings;
        s.hide_ip = privacy.hide_ip;
        s.force_relay = privacy.force_relay;
        s.tor = privacy.tor;
        let port = s.socks_port;
        if let Some(session) = &inner.session {
            session.send(Command::SetHideIp(privacy.hide_ip));
            session.send(Command::SetForceRelay(privacy.force_relay));
            let onion = state
                .ui()
                .last_room()
                .is_some_and(|r| protocol::link::is_onion_origin(&r.server));
            session.send(Command::SetNetwork(if privacy.tor || onion {
                Network::Tor(port.map(|p| std::net::SocketAddr::from(([127, 0, 0, 1], p))))
            } else {
                Network::Clearnet
            }));
        }
    }
    state.save_settings().await;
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
}

#[tauri::command]
pub async fn update_settings(state: St<'_>, patch: SettingsPatch) -> Result<Settings, String> {
    let settings = {
        let mut inner = state.inner.lock().await;
        let mut s = inner.settings.clone();
        if let Some(v) = patch.extract {
            s.extract = v;
            if let Some(session) = &inner.session {
                session.send(Command::SetExtract(v));
            }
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
        if let Some(server) = patch.server {
            s.server = protocol::link::normalize_origin(server.trim())
                .ok_or("The server must be an https:// address (or an onion address).")?;
        }
        inner.settings = s.sanitized();
        inner.settings.clone()
    };
    state.save_settings().await;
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
    state.inner.lock().await.settings.download_dir = Some(dir.clone());
    state.save_settings().await;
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

#[tauri::command]
pub async fn pro_checkout(state: St<'_>, tier: String) -> Result<CheckoutView, String> {
    let tier = Tier::from_name(&tier).ok_or("Unknown tier.")?;
    let (server, tor) = {
        let inner = state.inner.lock().await;
        (inner.settings.server.clone(), inner.settings.tor)
    };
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
    // In Tor mode the invoice is not opened in the clearnet browser.
    let tor = tor || protocol::link::is_onion_origin(&server);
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
