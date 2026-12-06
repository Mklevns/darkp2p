//! One room, for as long as the user stays in it: the CLI's driver, kept
//! running, with a send queue, a list of finished transfers, chat, and the
//! privacy switches. Turning Tor on or off joins the room again on the other
//! network; Hide my IP and the relay switch apply to the open room.

use std::collections::VecDeque;
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use os_integration::notify::Alert;
use protocol::link::RoomLink;
use protocol::room::{ChatFailure, TransferProgress};
use protocol::room::{Hidden, LocalPolicy, Notice, RoomInput, RoomState};
use serde::Serialize;
use storage::source::Source;
use tokio::sync::mpsc;
use transport::{ChatEvent, NetworkProfile, Offered, Room, RoomOptions, RoomUpdate, RtcSupport};

use crate::io::AppIo;
use crate::speed::{self, RateMeter};
use crate::wording::{self, LogLine, StatusView};

/// Files waiting to be offered, at most.
pub const MAX_QUEUE: usize = 1000;
/// Finished transfers shown, at most (the oldest go first).
pub const MAX_HISTORY: usize = 50;
/// Commands waiting for the session; the window cannot click faster.
pub const COMMAND_CAPACITY: usize = 64;
/// The longest chat message accepted from the window, in bytes; the room
/// machine applies the protocol's own, smaller, limit.
pub const MAX_CHAT_INPUT: usize = 16 * 1024;
/// Progress is shown at most this often.
const VIEW_INTERVAL: Duration = Duration::from_millis(250);

/// How the session reaches the server.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Network {
    Clearnet,
    /// Through Tor: this proxy, or the first of 9050 and 9150 that answers.
    Tor(Option<SocketAddr>),
}

/// No `Debug`: it holds the room key and the token.
pub struct Config {
    pub link: RoomLink,
    pub dir: PathBuf,
    pub extract: bool,
    pub hide_ip: bool,
    pub force_relay: bool,
    pub network: Network,
    pub token: String,
}

pub enum Command {
    Send(Vec<PathBuf>),
    CancelSend,
    ClearQueue,
    CancelReceive,
    Chat {
        local_id: u64,
        text: String,
    },
    /// The privacy switches, together: one command cannot be half applied.
    SetPrivacy {
        hide_ip: bool,
        force_relay: bool,
        network: Network,
    },
    SetExtract(bool),
    /// Where the next files are saved (`storage::names::destination` form).
    /// A file being received keeps its place.
    SetDir(PathBuf),
    SetToken(String),
    Reconnect,
    ResumeRelay,
}

/// What the window draws and the session tells.
pub trait Ui: Send + Sync + 'static {
    fn room(&self, view: &RoomView);
    fn log(&self, line: LogLine);
    fn chat(&self, event: ChatView);
    fn alert(&self, alert: Alert);
    /// A transfer started (true) or none is running any more (false).
    fn busy(&self, active: bool);
}

#[derive(Debug, Clone, Serialize)]
#[serde(tag = "kind", rename_all = "camelCase")]
pub enum ChatView {
    Received { text: String },
    Delivered { id: u64 },
    Failed { id: u64, reason: &'static str },
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TransferView {
    pub name: String,
    pub size: u64,
    pub done: u64,
    pub phase: &'static str,
    pub stats: String,
    pub bytes_per_second: Option<f64>,
    pub eta_seconds: Option<f64>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct HistoryItem {
    /// `sent` or `received`.
    pub direction: &'static str,
    pub name: String,
    pub size: u64,
    pub sha256: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RoomView {
    pub server: String,
    pub link: String,
    pub status: StatusView,
    pub can_send: bool,
    pub chat: bool,
    pub outgoing: Option<TransferView>,
    pub incoming: Option<TransferView>,
    pub queue: Vec<String>,
    pub history: Vec<HistoryItem>,
    pub relay_remaining: Option<u64>,
    pub hide_ip: bool,
    pub force_relay: bool,
    pub tor: bool,
}

pub struct SessionHandle {
    tx: mpsc::Sender<Command>,
    task: tokio::task::JoinHandle<()>,
    /// The room's server, as its link gives it.
    origin: String,
}

impl std::fmt::Debug for SessionHandle {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("SessionHandle")
    }
}

impl SessionHandle {
    /// False if the command could not be queued (the session ended or is flooded).
    pub fn send(&self, command: Command) -> bool {
        self.tx.try_send(command).is_ok()
    }

    /// For a command that must not be dropped: `send().await` on it waits
    /// for room in the queue (after the state lock is let go) and fails only
    /// if the session has ended.
    pub fn sender(&self) -> mpsc::Sender<Command> {
        self.tx.clone()
    }

    /// The server of the room: a token for another server is never handed to it.
    pub fn origin(&self) -> &str {
        &self.origin
    }

    /// Leaves the room: the connection closes and a partial download is deleted.
    pub async fn leave(self) {
        drop(self.tx);
        let _ = self.task.await;
    }
}

pub fn start(config: Config, ui: Arc<dyn Ui>) -> SessionHandle {
    let (tx, rx) = mpsc::channel(COMMAND_CAPACITY);
    let origin = config.link.origin.clone();
    let task = tokio::spawn(run(config, ui, rx));
    SessionHandle { tx, task, origin }
}

fn now_ms(epoch: Instant) -> u64 {
    u64::try_from(epoch.elapsed().as_millis()).unwrap_or(u64::MAX)
}

/// The queue, the transfer on its way and the finished ones.
#[derive(Debug, Default)]
pub struct Outbox {
    pub queue: VecDeque<PathBuf>,
    /// The file offered and not yet settled.
    pub in_flight: Option<PathBuf>,
    /// The file offered whose answer from the room has not come yet.
    pub offering: Option<PathBuf>,
}

impl Outbox {
    /// Adds what fits; returns how many were left out.
    pub fn push(&mut self, paths: Vec<PathBuf>) -> usize {
        let room = MAX_QUEUE.saturating_sub(self.queue.len());
        let total = paths.len();
        self.queue.extend(paths.into_iter().take(room));
        total.saturating_sub(room)
    }

    /// The file on its way did not arrive: it goes again first.
    pub fn requeue(&mut self) {
        if let Some(p) = self.in_flight.take() {
            self.queue.push_front(p);
        }
        if let Some(p) = self.offering.take() {
            self.queue.push_front(p);
        }
    }

    /// The room's answer to the file being offered.
    pub fn offered(&mut self, offered: Offered) {
        let Some(path) = self.offering.take() else {
            return;
        };
        match offered {
            Offered::Taken => self.in_flight = Some(path),
            // The room stopped being ready while the item was listed: it goes
            // back to the front and is offered at the next ready snapshot.
            Offered::NotReady => self.queue.push_front(path),
            // Too large, or does not fit the relay: the notice says so.
            Offered::Refused => {}
        }
    }

    pub fn settle(&mut self) -> Option<PathBuf> {
        self.in_flight.take()
    }
}

fn display_name(path: &Path) -> String {
    path.file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| path.to_string_lossy().into_owned())
}

struct Meters {
    tx: (Option<u64>, RateMeter),
    rx: (Option<u64>, RateMeter),
}

fn transfer_view(
    p: &TransferProgress,
    meter: &mut (Option<u64>, RateMeter),
    now: u64,
) -> TransferView {
    // Each transfer, a retry included, starts a new meter.
    let key = Some(p.transfer);
    if meter.0 != key {
        *meter = (key, RateMeter::default());
    }
    meter.1.add(now, p.bytes_done);
    let rate = meter.1.rate();
    TransferView {
        name: p.name.clone(),
        size: p.size,
        done: p.bytes_done,
        phase: p.phase,
        stats: speed::stats_text(p.bytes_done, p.size, rate),
        bytes_per_second: rate,
        eta_seconds: speed::eta_ms(p.bytes_done, p.size, rate).map(|ms| ms / 1000.0),
    }
}

fn is_active(p: Option<&TransferProgress>) -> bool {
    p.is_some_and(|p| {
        matches!(
            p.phase,
            "offered" | "sending" | "awaiting-complete" | "receiving" | "verifying"
        )
    })
}

fn chat_reason(r: ChatFailure) -> &'static str {
    match r {
        ChatFailure::Unavailable => "Chat is not available right now.",
        ChatFailure::Empty => "Type a message first.",
        ChatFailure::TooLong => "The message is too long.",
        ChatFailure::Busy => "Wait for the peer to receive the earlier messages.",
        ChatFailure::NoRelayBudget => "Not enough relay allowance left in this room.",
        ChatFailure::SessionEnded => "The session ended before the peer confirmed it.",
    }
}

/// Everything that outlives one connection to the room.
struct Session {
    config: Config,
    ui: Arc<dyn Ui>,
    io: Arc<Mutex<AppIo>>,
    outbox: Outbox,
    history: VecDeque<HistoryItem>,
    meters: Meters,
    epoch: Instant,
    busy: bool,
    /// The last snapshot, for redrawing when only the settings changed.
    last: Option<transport::RoomSnapshot>,
    dirty: bool,
    last_view: Option<Instant>,
}

enum End {
    Left,
    Rejoin,
}

async fn run(config: Config, ui: Arc<dyn Ui>, mut rx: mpsc::Receiver<Command>) {
    let io = Arc::new(Mutex::new(AppIo::new(config.dir.clone())));
    let mut s = Session {
        config,
        ui,
        io,
        outbox: Outbox::default(),
        history: VecDeque::new(),
        meters: Meters {
            tx: (None, RateMeter::default()),
            rx: (None, RateMeter::default()),
        },
        epoch: Instant::now(),
        busy: false,
        last: None,
        dirty: true,
        last_view: None,
    };
    loop {
        let profile = match profile(s.config.network).await {
            Ok(p) => p,
            Err(e) => {
                s.ui.log(LogLine {
                    text: e,
                    class: "err",
                });
                // Wait for the user to change the network or leave.
                match wait_for_network(&mut s, &mut rx).await {
                    End::Rejoin => continue,
                    End::Left => break,
                }
            }
        };
        let webrtc = (!profile.is_tor()).then(RtcSupport::default);
        let policy = s.policy(webrtc.is_some());
        let started = Room::start(
            s.config.link.clone(),
            RoomOptions {
                profile,
                policy,
                token: s.config.token.clone(),
                webrtc,
            },
            s.io.clone(),
        );
        let (room, updates) = match started {
            Ok(r) => r,
            Err(e) => {
                s.ui.log(LogLine {
                    text: e.to_string(),
                    class: "err",
                });
                match wait_for_network(&mut s, &mut rx).await {
                    End::Rejoin => continue,
                    End::Left => break,
                }
            }
        };
        let end = drive(&mut s, &room, updates, &mut rx).await;
        room.close().await;
        match end {
            End::Left => break,
            End::Rejoin => {
                s.outbox.requeue();
                s.ui.log(LogLine {
                    text: if matches!(s.config.network, Network::Tor(_)) {
                        "Rejoining the room through Tor.".into()
                    } else {
                        "Rejoining the room without Tor.".into()
                    },
                    class: "",
                });
            }
        }
    }
    if s.busy {
        s.ui.busy(false);
    }
}

pub(crate) async fn profile(network: Network) -> Result<NetworkProfile, String> {
    let socks = match network {
        Network::Clearnet => return Ok(NetworkProfile::Clearnet),
        Network::Tor(Some(addr)) => addr,
        Network::Tor(None) => transport::socks::detect_tor().await.ok_or(
            "Tor is on, but no Tor proxy answers on 127.0.0.1:9050 or 9150. Start Tor or Tor Browser, or turn Tor off.",
        )?,
    };
    let mut r = [0u8; 16];
    getrandom::fill(&mut r).map_err(|e| e.to_string())?;
    Ok(NetworkProfile::Tor {
        socks,
        isolation: Some(protocol::bytes::to_hex(&r)),
    })
}

/// No room is open (no Tor proxy, or it refused to start): only settings and leaving.
async fn wait_for_network(s: &mut Session, rx: &mut mpsc::Receiver<Command>) -> End {
    // A room that never started still shows (connecting), with Leave, so it
    // can be left; the log says why it did not start.
    if s.last.is_none() {
        s.last = Some(transport::RoomSnapshot {
            state: RoomState::Connecting {
                attempt: 0,
                reconnecting: false,
            },
            can_send: false,
            outgoing: None,
            incoming: None,
            incoming_mime: None,
        });
    }
    s.dirty = true;
    s.redraw(true);
    loop {
        match rx.recv().await {
            None => return End::Left,
            Some(Command::SetPrivacy {
                hide_ip,
                force_relay,
                network,
            }) => {
                s.config.hide_ip = hide_ip;
                s.config.force_relay = force_relay;
                s.config.network = network;
                return End::Rejoin;
            }
            Some(other) => s.apply_offline(other),
        }
    }
}

impl Session {
    fn policy(&self, web_rtc_available: bool) -> LocalPolicy {
        LocalPolicy {
            force_ws_relay: self.config.force_relay,
            hide_ip: self.config.hide_ip,
            web_rtc_available,
            ..LocalPolicy::default()
        }
    }

    /// A command while no room is open.
    fn apply_offline(&mut self, command: Command) {
        match command {
            Command::Send(paths) => self.enqueue(paths),
            Command::ClearQueue => self.outbox.queue.clear(),
            Command::SetExtract(on) => self.config.extract = on,
            Command::SetToken(t) => self.config.token = t,
            Command::SetDir(dir) => self.set_dir(dir),
            _ => {}
        }
        self.dirty = true;
    }

    fn set_dir(&mut self, dir: PathBuf) {
        if let Ok(mut io) = self.io.lock() {
            io.set_dir(dir.clone());
        }
        self.config.dir = dir;
    }

    fn enqueue(&mut self, paths: Vec<PathBuf>) {
        let left_out = self.outbox.push(paths);
        if left_out > 0 {
            self.ui.log(LogLine {
                text: format!("The queue is full: {left_out} files were not added."),
                class: "err",
            });
        }
        self.dirty = true;
    }

    fn view(&mut self) -> Option<RoomView> {
        let snap = self.last.as_ref()?;
        let now = now_ms(self.epoch);
        let outgoing = snap
            .outgoing
            .as_ref()
            .map(|p| transfer_view(p, &mut self.meters.tx, now));
        let incoming = snap
            .incoming
            .as_ref()
            .map(|p| transfer_view(p, &mut self.meters.rx, now));
        let (chat, relay_remaining) = match &snap.state {
            RoomState::Ready(r) => (r.chat, r.relay_remaining),
            _ => (false, None),
        };
        Some(RoomView {
            server: self.config.link.origin.clone(),
            link: self.config.link.share_url(),
            status: wording::status(&snap.state),
            can_send: snap.can_send,
            chat,
            outgoing,
            incoming,
            queue: self.outbox.queue.iter().map(|p| display_name(p)).collect(),
            history: self.history.iter().cloned().collect(),
            relay_remaining,
            hide_ip: self.config.hide_ip,
            force_relay: self.config.force_relay,
            tor: matches!(self.config.network, Network::Tor(_)),
        })
    }

    /// Draws now if something other than progress changed, else at most every
    /// [`VIEW_INTERVAL`].
    fn redraw(&mut self, force: bool) {
        let due = self.last_view.is_none_or(|t| t.elapsed() >= VIEW_INTERVAL);
        if !(self.dirty && (force || due)) {
            return;
        }
        if let Some(v) = self.view() {
            self.ui.room(&v);
            self.dirty = false;
            self.last_view = Some(Instant::now());
        }
    }

    fn record(&mut self, item: HistoryItem) {
        if self.history.len() >= MAX_HISTORY {
            self.history.pop_front();
        }
        self.history.push_back(item);
    }
}

async fn drive(
    s: &mut Session,
    room: &Room,
    mut updates: mpsc::Receiver<RoomUpdate>,
    rx: &mut mpsc::Receiver<Command>,
) -> End {
    let mut accepting = false;
    let mut tick = tokio::time::interval(VIEW_INTERVAL);
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    loop {
        tokio::select! {
            u = updates.recv() => match u {
                Some(u) => on_update(s, room, u, &mut accepting).await,
                None => {
                    s.ui.log(LogLine { text: "The room stopped.".into(), class: "err" });
                    return wait_for_network(s, rx).await;
                }
            },
            c = rx.recv() => match c {
                None => return End::Left,
                Some(c) => {
                    if let Some(end) = on_command(s, room, c).await {
                        return end;
                    }
                }
            },
            _ = tick.tick() => s.redraw(false),
        }
    }
}

async fn on_command(s: &mut Session, room: &Room, command: Command) -> Option<End> {
    match command {
        Command::Send(paths) => {
            s.enqueue(paths);
            // A ready, idle room sends no new snapshot: offer now.
            offer_if_idle(s, room).await;
            s.redraw(true);
        }
        Command::ClearQueue => {
            s.outbox.queue.clear();
            s.dirty = true;
        }
        Command::CancelSend => room.post(RoomInput::CancelSend).await,
        Command::CancelReceive => room.post(RoomInput::CancelReceive).await,
        Command::Chat { local_id, text } => {
            room.post(RoomInput::SendChat {
                local_id,
                text: Hidden(text),
            })
            .await
        }
        Command::SetPrivacy {
            hide_ip,
            force_relay,
            network,
        } => {
            s.config.hide_ip = hide_ip;
            s.config.force_relay = force_relay;
            s.dirty = true;
            if network != s.config.network {
                // The new room starts with the new policy.
                s.config.network = network;
                return Some(End::Rejoin);
            }
            let p = s.policy(!matches!(s.config.network, Network::Tor(_)));
            room.post(RoomInput::SetPolicy(p)).await;
        }
        Command::SetExtract(on) => s.config.extract = on,
        Command::SetDir(dir) => s.set_dir(dir),
        Command::SetToken(t) => {
            s.config.token = t.clone();
            room.post(RoomInput::SetToken(Hidden(t))).await;
        }
        Command::Reconnect => room.post(RoomInput::Reconnect).await,
        Command::ResumeRelay => room.post(RoomInput::ResumeRelay).await,
    }
    s.redraw(true);
    None
}

async fn on_update(s: &mut Session, room: &Room, update: RoomUpdate, accepting: &mut bool) {
    match update {
        RoomUpdate::Notice(event) => {
            if let Some(line) = wording::log_line(&event) {
                s.ui.log(line);
            }
            if let Some(alert) = wording::alert(&event) {
                s.ui.alert(alert);
            }
            match event.notice {
                Notice::Delivered => {
                    let path = s.outbox.settle();
                    let sha256 = s.io.lock().ok().and_then(|io| io.outgoing_sha256());
                    let size = s
                        .last
                        .as_ref()
                        .and_then(|l| l.outgoing.as_ref())
                        .map_or(0, |o| o.size);
                    s.record(HistoryItem {
                        direction: "sent",
                        name: path.as_deref().map(display_name).unwrap_or_default(),
                        size,
                        sha256,
                    });
                }
                Notice::Saved => {
                    let saved = s.io.lock().ok().and_then(|mut io| io.last_saved.take());
                    if let Some(saved) = saved {
                        s.record(HistoryItem {
                            direction: "received",
                            name: display_name(&saved.path),
                            size: saved.size,
                            sha256: Some(saved.sha256.clone()),
                        });
                        let is_tar = saved
                            .path
                            .extension()
                            .is_some_and(|e| e.eq_ignore_ascii_case("tar"));
                        if s.config.extract && is_tar {
                            unpack(saved.path, s.ui.clone());
                        }
                    }
                }
                Notice::SendInterrupted => s.outbox.requeue(),
                Notice::NotSentDeclined
                | Notice::NotSentPeerBusy
                | Notice::NotSentTooLargeForPeer
                | Notice::SendAborted
                | Notice::SendCancelled
                | Notice::ReceiverAborted
                | Notice::SentUnconfirmed
                | Notice::DoesNotFitRelay
                | Notice::FileTooLarge => {
                    s.outbox.settle();
                }
                _ => {}
            }
            s.dirty = true;
            s.redraw(true);
        }
        RoomUpdate::Offered(offered) => {
            s.outbox.offered(offered);
            s.dirty = true;
            // After a refusal the room may stay as it was: offer the next one.
            offer_if_idle(s, room).await;
            s.redraw(true);
        }
        RoomUpdate::Chat(event) => {
            let view = match event {
                ChatEvent::Received(text) => {
                    s.ui.alert(Alert::Chat);
                    ChatView::Received { text }
                }
                ChatEvent::Delivered(id) => ChatView::Delivered { id },
                ChatEvent::Failed(id, why) => ChatView::Failed {
                    id,
                    reason: chat_reason(why),
                },
            };
            s.ui.chat(view);
        }
        RoomUpdate::Snapshot(snap) => {
            let state_changed = s.last.as_ref().is_none_or(|l| {
                l.state != snap.state
                    || l.can_send != snap.can_send
                    || l.outgoing.as_ref().map(|o| o.phase)
                        != snap.outgoing.as_ref().map(|o| o.phase)
                    || l.incoming.as_ref().map(|o| o.phase)
                        != snap.incoming.as_ref().map(|o| o.phase)
            });
            let active = is_active(snap.outgoing.as_ref()) || is_active(snap.incoming.as_ref());
            if active != s.busy {
                s.busy = active;
                s.ui.busy(active);
            }
            accept_incoming(s, room, &snap, accepting).await;
            s.last = Some(snap);
            s.dirty = true;
            offer_if_idle(s, room).await;
            s.redraw(state_changed);
        }
    }
}

/// Accepts each offer into a fresh part file, or declines it for lack of space.
async fn accept_incoming(
    s: &mut Session,
    room: &Room,
    snap: &transport::RoomSnapshot,
    accepting: &mut bool,
) {
    match &snap.incoming {
        Some(inc) if inc.phase == "offered" => {
            if *accepting {
                return;
            }
            *accepting = true;
            // The name it will be saved under decides whether it is unpacked.
            let tar = storage::names::safe_file_name(&inc.name)
                .to_ascii_lowercase()
                .ends_with(".tar");
            let copies = if s.config.extract && tar { 2 } else { 1 };
            if let Ok(false) = storage::space::fits(&s.config.dir, inc.size, copies) {
                s.ui.log(LogLine {
                    text: format!("Declined {}: not enough free space.", inc.name),
                    class: "err",
                });
                room.post(RoomInput::DeclineIncoming(
                    protocol::ctrl::DeclineReason::Size,
                ))
                .await;
                return;
            }
            let prepared =
                s.io.lock()
                    .map_err(|_| "I/O state lost".to_owned())
                    .and_then(|mut io| {
                        io.prepare_incoming(inc.transfer, &inc.name)
                            .map_err(|e| e.to_string())
                    });
            match prepared {
                Ok(()) => room.post(RoomInput::AcceptIncoming).await,
                Err(e) => {
                    s.ui.log(LogLine {
                        text: format!("Cannot save in the download folder: {e}"),
                        class: "err",
                    });
                    room.post(RoomInput::DeclineIncoming(
                        protocol::ctrl::DeclineReason::User,
                    ))
                    .await;
                }
            }
        }
        _ => *accepting = false,
    }
}

/// Offers the next file of the queue when the room can send and nothing is
/// on its way. Snapshots come only when the room changes, so this also runs
/// when a file is queued and when an offer is answered.
async fn offer_if_idle(s: &mut Session, room: &Room) {
    let can_send = s.last.as_ref().is_some_and(|l| l.can_send);
    if can_send && s.outbox.in_flight.is_none() && s.outbox.offering.is_none() {
        offer_next(s, room).await;
    }
}

/// Offers the next file of the queue. One that cannot be read is skipped.
async fn offer_next(s: &mut Session, room: &Room) {
    while let Some(path) = s.outbox.queue.pop_front() {
        let p = path.clone();
        let opened = tokio::task::spawn_blocking(move || Source::open(&p))
            .await
            .map_err(|e| e.to_string())
            .and_then(|r| r.map_err(|e| e.to_string()));
        let source = match opened {
            Ok(source) => source,
            Err(e) => {
                s.ui.log(LogLine {
                    text: format!("{} cannot be sent: {e}", display_name(&path)),
                    class: "err",
                });
                continue;
            }
        };
        if source.skipped() > 0 {
            s.ui.log(LogLine {
                text: format!(
                    "{} links or special files were left out of {}.",
                    source.skipped(),
                    display_name(&path)
                ),
                class: "",
            });
        }
        let (name, size, mime) = (
            source.name().to_owned(),
            source.size(),
            source.mime().to_owned(),
        );
        match s.io.lock() {
            Ok(mut io) => io.set_outgoing(source),
            Err(_) => return,
        }
        // The answer comes as an update (`Offered`).
        room.offer(Hidden(name), size, mime).await;
        s.outbox.offering = Some(path);
        return;
    }
}

/// Unpacks a received folder beside its archive, then deletes the archive.
/// A refused or failed unpack keeps the archive.
fn unpack(archive: PathBuf, ui: Arc<dyn Ui>) {
    tokio::spawn(async move {
        let result = tokio::task::spawn_blocking(move || {
            let dir = archive.parent().map(PathBuf::from).unwrap_or_default();
            let out = storage::tar::extract(&archive, &dir)?;
            std::fs::remove_file(&archive)?;
            Ok::<_, std::io::Error>(out)
        })
        .await;
        ui.log(match result {
            Ok(Ok(out)) => LogLine {
                text: format!("Unpacked the folder: {} files.", out.files),
                class: "ok",
            },
            Ok(Err(e)) => LogLine {
                text: format!("Kept the archive, not unpacked: {e}"),
                class: "err",
            },
            Err(e) => LogLine {
                text: format!("Kept the archive, not unpacked: {e}"),
                class: "err",
            },
        });
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_rooms_answer_settles_the_offered_file() {
        let mut o = Outbox::default();
        let (a, b, c) = (PathBuf::from("a"), PathBuf::from("b"), PathBuf::from("c"));
        o.offering = Some(a.clone());
        o.offered(Offered::NotReady);
        assert_eq!((o.queue.front(), o.offering.as_ref()), (Some(&a), None));
        o.queue.clear();
        o.offering = Some(b.clone());
        o.offered(Offered::Taken);
        assert_eq!(o.in_flight.as_ref(), Some(&b));
        o.in_flight = None;
        o.offering = Some(c.clone());
        o.offered(Offered::Refused);
        assert!(o.queue.is_empty() && o.in_flight.is_none() && o.offering.is_none());
        // A rejoin while an answer is awaited offers the file again.
        o.offering = Some(c.clone());
        o.requeue();
        assert_eq!(o.queue.front(), Some(&c));
        // An answer with nothing offered changes nothing.
        o.offered(Offered::Taken);
        assert!(o.in_flight.is_none());
    }

    #[test]
    fn the_queue_is_capped_and_requeues_first() {
        let mut o = Outbox::default();
        let many: Vec<PathBuf> = (0..MAX_QUEUE + 5)
            .map(|i| PathBuf::from(i.to_string()))
            .collect();
        assert_eq!(o.push(many), 5);
        assert_eq!(o.queue.len(), MAX_QUEUE);
        let first = o.queue.pop_front().unwrap();
        o.in_flight = Some(first.clone());
        o.requeue();
        assert_eq!(o.queue.front(), Some(&first));
        assert!(o.in_flight.is_none());
        o.requeue();
        assert_eq!(o.queue.len(), MAX_QUEUE);
    }

    #[test]
    fn transfers_in_progress_keep_the_machine_awake() {
        let p = |phase| TransferProgress {
            transfer: 1,
            name: "a".into(),
            size: 1,
            bytes_done: 0,
            phase,
        };
        for phase in [
            "offered",
            "sending",
            "awaiting-complete",
            "receiving",
            "verifying",
        ] {
            assert!(is_active(Some(&p(phase))), "{phase}");
        }
        for phase in [
            "delivered",
            "complete",
            "aborted",
            "declined",
            "unconfirmed",
        ] {
            assert!(!is_active(Some(&p(phase))), "{phase}");
        }
        assert!(!is_active(None));
    }

    #[test]
    fn a_view_of_a_transfer() {
        let mut meter = (None, RateMeter::default());
        let p = TransferProgress {
            transfer: 1,
            name: "a".into(),
            size: 4096,
            bytes_done: 0,
            phase: "sending",
        };
        let v = transfer_view(&p, &mut meter, 0);
        assert_eq!((v.done, v.bytes_per_second), (0, None));
        let p2 = TransferProgress {
            bytes_done: 1024,
            ..p.clone()
        };
        let v = transfer_view(&p2, &mut meter, 1000);
        assert_eq!(v.bytes_per_second, Some(1024.0));
        assert_eq!(v.eta_seconds, Some(3.0));
        assert_eq!(v.stats, "1.0 KB of 4.0 KB • 1.0 KB/s • 3 s left");
        // Another file: the meter starts again.
        let other = TransferProgress { transfer: 2, ..p };
        assert_eq!(
            transfer_view(&other, &mut meter, 2000).bytes_per_second,
            None
        );
    }
}
