//! A live room: [`RoomMachine`] connected to real sockets, timers and files.
//!
//! Everything that happens (socket messages, timers, I/O results, user
//! actions) becomes a [`RoomInput`] in one bounded queue, handled by one task.
//! The machine's effects are carried out in the order it returns them. This is
//! the only code that touches the machine.

use std::collections::{HashMap, VecDeque};
use std::io;
use std::sync::{Arc, Mutex};
use std::time::Instant;

use futures_util::StreamExt;
use protocol::link::RoomLink;
use protocol::room::{
    Bytes, ChannelKind, ChannelRef, ChatFailure, CloseCause, Hidden, LocalPolicy, RoomEffect,
    RoomEnv, RoomEvent, RoomInput, RoomMachine, RoomState, TimerId, TransferProgress,
};
use protocol::signaling::ServerMessage;
use tokio::sync::mpsc;
use tokio::task::JoinHandle;
use tokio_tungstenite::tungstenite::Message;

use crate::endpoint::{NetworkProfile, ServerEndpoint};
use crate::relay::{self, OutQueue, Outbound};
use crate::signaling::{self, ConnectError, SignalBudget, Verdict};
use crate::webrtc::{PeerHandle, RtcSupport};

/// Inputs waiting for the machine. Socket readers wait when it is full, so a
/// machine that falls behind slows the relay sender down through TCP.
pub const INBOX_CAPACITY: usize = 1024;
/// Updates waiting for the host; the loop waits when it is full.
pub const UPDATES_CAPACITY: usize = 1024;
/// File operations waiting for the I/O worker. The machine keeps far fewer in
/// flight (its credit window); past this one, the operation fails.
pub const IO_QUEUE_CAPACITY: usize = 1024;

/// Reads the file being sent and writes the one being received. Called on a
/// blocking thread, one operation at a time, in the order the machine asked.
pub trait TransferIo: Send {
    fn read(&mut self, transfer: u64, offset: u64, length: usize) -> io::Result<Vec<u8>>;
    fn write(&mut self, transfer: u64, bytes: &[u8]) -> io::Result<()>;
    /// The file is complete and verified: make it durable and visible.
    fn commit(&mut self, transfer: u64) -> io::Result<()>;
    /// The transfer ended without a verified file: delete what was written.
    fn discard(&mut self, transfer: u64) -> io::Result<()>;
}

pub type SharedIo = Arc<Mutex<dyn TransferIo>>;

/// What the room shows besides its state.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RoomSnapshot {
    pub state: RoomState,
    pub can_send: bool,
    pub outgoing: Option<TransferProgress>,
    pub incoming: Option<TransferProgress>,
    pub incoming_mime: Option<String>,
}

#[derive(Clone, PartialEq, Eq)]
pub enum ChatEvent {
    Received(String),
    Delivered(u64),
    Failed(u64, ChatFailure),
}

impl std::fmt::Debug for ChatEvent {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Received(_) => f.write_str("Received(***)"),
            Self::Delivered(id) => write!(f, "Delivered({id})"),
            Self::Failed(id, why) => write!(f, "Failed({id}, {why:?})"),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RoomUpdate {
    Snapshot(RoomSnapshot),
    Notice(RoomEvent),
    Chat(ChatEvent),
    /// What the room did with the file of the last [`Room::offer`], in order
    /// with the other updates (after the snapshot that shows a taken file).
    Offered(Offered),
}

pub struct RoomOptions {
    pub profile: NetworkProfile,
    pub policy: LocalPolicy,
    pub token: String,
    /// None: this room has no WebRTC (Tor mode, or turned off), and the
    /// machine is told so whatever `policy` says.
    pub webrtc: Option<RtcSupport>,
}

impl std::fmt::Debug for RoomOptions {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RoomOptions")
            .field("profile", &self.profile)
            .field("policy", &self.policy)
            .field("token", &if self.token.is_empty() { "" } else { "***" })
            .field("webrtc", &self.webrtc.is_some())
            .finish()
    }
}

#[derive(Debug, PartialEq, Eq)]
pub enum StartError {
    /// The link's room ID is not one the machine accepts.
    InvalidRoom,
    /// An onion server on a clearnet profile.
    OnionNeedsTor,
    /// WebRTC was offered on a Tor profile.
    WebRtcInTor,
}

impl std::fmt::Display for StartError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::InvalidRoom => "not a valid room link",
            Self::OnionNeedsTor => "an onion server is reached through Tor only",
            Self::WebRtcInTor => "WebRTC must not exist in Tor mode",
        })
    }
}

impl std::error::Error for StartError {}

/// The time and randomness the machine needs, from the OS.
#[derive(Debug)]
pub struct SystemEnv {
    epoch: Instant,
}

impl Default for SystemEnv {
    fn default() -> Self {
        Self {
            epoch: Instant::now(),
        }
    }
}

impl RoomEnv for SystemEnv {
    fn now_ms(&mut self) -> i64 {
        i64::try_from(self.epoch.elapsed().as_millis()).unwrap_or(i64::MAX)
    }

    fn random_bytes(&mut self, out: &mut [u8]) {
        // Keys, nonces and IVs come from here. Without the OS generator there
        // is nothing safe to continue with.
        getrandom::fill(out).unwrap_or_else(|e| panic!("the OS random generator failed: {e}"));
    }

    fn jitter(&mut self) -> f64 {
        let mut b = [0u8; 8];
        self.random_bytes(&mut b);
        (u64::from_le_bytes(b) >> 11) as f64 / (1u64 << 53) as f64
    }
}

enum Msg {
    Input(RoomInput),
    /// A `SendFile` whose sender learns what the room did with it, from a
    /// [`RoomUpdate::Offered`].
    Offer(RoomInput),
    Timer(TimerId, u64),
    Close,
}

/// What the room did with an offered file.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Offered {
    /// A transfer started for it.
    Taken,
    /// The room was not ready (the peer had just left, say), or has closed:
    /// offer it again once a snapshot says the room can send.
    NotReady,
    /// The room refused it, with a notice (too large, does not fit the relay).
    Refused,
}

/// The handle the host keeps: post inputs, read updates, close.
#[derive(Debug)]
pub struct Room {
    inbox: mpsc::Sender<Msg>,
    task: JoinHandle<()>,
    /// The file worker. It ends once the loop has ended (its job queue
    /// closes) and its current job is done.
    io_task: JoinHandle<()>,
}

impl std::fmt::Debug for Msg {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::Input(_) => "Input",
            Self::Offer(..) => "Offer",
            Self::Timer(..) => "Timer",
            Self::Close => "Close",
        })
    }
}

impl Room {
    /// Joins the room. Updates arrive on the returned receiver, which the host
    /// must keep reading.
    pub fn start(
        link: RoomLink,
        options: RoomOptions,
        io: SharedIo,
    ) -> Result<(Room, mpsc::Receiver<RoomUpdate>), StartError> {
        let endpoint = ServerEndpoint::new(&link.origin).ok_or(StartError::InvalidRoom)?;
        if !endpoint.allows(&options.profile) {
            return Err(StartError::OnionNeedsTor);
        }
        if options.profile.is_tor() && options.webrtc.is_some() {
            return Err(StartError::WebRtcInTor);
        }
        let mut policy = options.policy;
        policy.web_rtc_available &= options.webrtc.is_some();
        let machine = RoomMachine::new(
            &link.room_id,
            link.key.clone(),
            SystemEnv::default(),
            policy,
            &options.token,
        )
        .ok_or(StartError::InvalidRoom)?;
        let (inbox, rx) = mpsc::channel(INBOX_CAPACITY);
        let (updates, updates_rx) = mpsc::channel(UPDATES_CAPACITY);
        let (jobs, jobs_rx) = mpsc::channel(IO_QUEUE_CAPACITY);
        let io_task = tokio::spawn(io_worker(io, jobs_rx, inbox.clone()));
        let runner = Runner {
            machine,
            endpoint,
            profile: options.profile,
            webrtc: options.webrtc,
            inbox: inbox.clone(),
            updates,
            jobs,
            local: VecDeque::new(),
            sockets: HashMap::new(),
            peers: HashMap::new(),
            current_pc: None,
            budget: SignalBudget::default(),
            timers: HashMap::new(),
            last: None,
        };
        let task = tokio::spawn(runner.run(rx));
        Ok((
            Room {
                inbox,
                task,
                io_task,
            },
            updates_rx,
        ))
    }

    /// A user action. A policy that asks for WebRTC where this room has none
    /// is corrected by the loop, not obeyed.
    pub async fn post(&self, input: RoomInput) {
        let _ = self.inbox.send(Msg::Input(input)).await;
    }

    /// Offers a file (as `RoomInput::SendFile`). What the room did with it
    /// comes back as a [`RoomUpdate::Offered`]: the host keeps reading
    /// updates meanwhile, so the loop is never stuck sending one to a host
    /// that waits for it. A host that prepared the file keeps it for its next
    /// offer after [`Offered::NotReady`]. Nothing comes back if the room has
    /// closed.
    pub async fn offer(&self, name: Hidden, size: u64, mime: String) {
        let input = RoomInput::SendFile { name, size, mime };
        let _ = self.inbox.send(Msg::Offer(input)).await;
    }

    /// Leaves the room and releases everything. Returns once no job of this
    /// room can still touch the host's files: a host that reuses its
    /// [`TransferIo`] for the next room (whose transfer numbers start again)
    /// never sees a late write, commit or read from this one.
    pub async fn close(self) {
        let _ = self.inbox.send(Msg::Close).await;
        let _ = self.task.await;
        // The loop has ended and dropped its job sender, and the inbox has no
        // reader: the worker finishes the job it may be running, then stops
        // without starting another.
        let _ = self.io_task.await;
    }
}

struct Socket {
    out: OutQueue,
    task: JoinHandle<()>,
    /// Ends (sent or dropped) once the writer has written what was queued.
    drained: tokio::sync::oneshot::Receiver<()>,
}

/// How long leaving the room waits for a socket's queued frames (the last may
/// be the completion or an abort the peer must see) before closing it.
const SOCKET_FLUSH_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(2);

enum Job {
    Read {
        transfer: u64,
        offset: u64,
        length: usize,
    },
    Write {
        transfer: u64,
        bytes: Vec<u8>,
    },
    Commit {
        transfer: u64,
    },
    Discard {
        transfer: u64,
    },
}

impl Job {
    /// The input that reports a refused job (the I/O queue was full).
    fn failure(&self) -> Option<RoomInput> {
        match *self {
            Job::Read { transfer, .. } => Some(RoomInput::ChunkReadFailed { transfer }),
            Job::Write { transfer, .. } | Job::Commit { transfer } => {
                Some(RoomInput::SinkFailed { transfer })
            }
            Job::Discard { .. } => None,
        }
    }

    fn run(self, io: &mut dyn TransferIo) -> Option<RoomInput> {
        match self {
            Job::Read {
                transfer,
                offset,
                length,
            } => Some(match io.read(transfer, offset, length) {
                Ok(bytes) if bytes.len() == length => RoomInput::ChunkRead {
                    transfer,
                    bytes: Bytes(bytes),
                },
                _ => RoomInput::ChunkReadFailed { transfer },
            }),
            Job::Write { transfer, bytes } => Some(match io.write(transfer, &bytes) {
                Ok(()) => RoomInput::ChunkWritten { transfer },
                Err(_) => RoomInput::SinkFailed { transfer },
            }),
            Job::Commit { transfer } => Some(match io.commit(transfer) {
                Ok(()) => RoomInput::SinkCommitted { transfer },
                Err(_) => RoomInput::SinkFailed { transfer },
            }),
            Job::Discard { transfer } => {
                let _ = io.discard(transfer);
                None
            }
        }
    }
}

async fn io_worker(io: SharedIo, mut jobs: mpsc::Receiver<Job>, inbox: mpsc::Sender<Msg>) {
    while let Some(job) = jobs.recv().await {
        // The room has closed: jobs still queued belong to nobody.
        if inbox.is_closed() {
            return;
        }
        let io = io.clone();
        let fallback = job.failure();
        let result = tokio::task::spawn_blocking(move || match io.lock() {
            Ok(mut io) => job.run(&mut *io),
            Err(_) => job.failure(),
        })
        .await
        .unwrap_or(fallback);
        if let Some(input) = result
            && inbox.send(Msg::Input(input)).await.is_err()
        {
            return;
        }
    }
}

struct Runner {
    machine: RoomMachine<SystemEnv>,
    endpoint: ServerEndpoint,
    profile: NetworkProfile,
    webrtc: Option<RtcSupport>,
    inbox: mpsc::Sender<Msg>,
    updates: mpsc::Sender<RoomUpdate>,
    jobs: mpsc::Sender<Job>,
    /// Inputs the loop gives itself; handled before the next queued message.
    local: VecDeque<RoomInput>,
    sockets: HashMap<u64, Socket>,
    peers: HashMap<u64, PeerHandle>,
    /// The newest WebRTC session: an SDP over the server's caps ends it.
    current_pc: Option<u64>,
    budget: SignalBudget,
    timers: HashMap<TimerId, (u64, Option<JoinHandle<()>>)>,
    last: Option<RoomSnapshot>,
}

impl Runner {
    async fn run(mut self, mut rx: mpsc::Receiver<Msg>) {
        let effects = self.machine.start();
        if !self.execute(effects).await {
            return self.shutdown().await;
        }
        loop {
            let msg = match self.local.pop_front() {
                Some(input) => Msg::Input(input),
                None => match rx.recv().await {
                    Some(msg) => msg,
                    None => break,
                },
            };
            let mut offered = None;
            let effects = match msg {
                Msg::Close => break,
                Msg::Input(input) => {
                    if let RoomInput::Server {
                        msg: ServerMessage::Ready { .. },
                        ..
                    } = &input
                    {
                        self.budget.reset();
                    }
                    let input = match input {
                        RoomInput::SetPolicy(mut p) => {
                            p.web_rtc_available &= self.webrtc.is_some();
                            RoomInput::SetPolicy(p)
                        }
                        other => other,
                    };
                    self.machine.handle(input)
                }
                Msg::Offer(input) => {
                    let ready = self.machine.can_send();
                    let before = self.machine.outgoing().map(|t| t.transfer);
                    let effects = self.machine.handle(input);
                    let after = self.machine.outgoing().map(|t| t.transfer);
                    offered = Some(if after.is_some() && after != before {
                        Offered::Taken
                    } else if ready {
                        Offered::Refused
                    } else {
                        Offered::NotReady
                    });
                    effects
                }
                Msg::Timer(id, generation) => {
                    match self.timers.get(&id) {
                        Some((g, _)) if *g == generation => {}
                        _ => continue,
                    }
                    self.timers.insert(id, (generation, None));
                    self.machine.handle(RoomInput::TimerFired(id))
                }
            };
            if !self.execute(effects).await {
                break;
            }
            if let Some(o) = offered
                && !self.update(RoomUpdate::Offered(o)).await
            {
                break;
            }
        }
        self.shutdown().await;
    }

    /// False once the host has stopped reading updates.
    async fn execute(&mut self, effects: Vec<RoomEffect>) -> bool {
        for effect in effects {
            if !self.apply(effect).await {
                return false;
            }
        }
        let snapshot = RoomSnapshot {
            state: self.machine.state(),
            can_send: self.machine.can_send(),
            outgoing: self.machine.outgoing(),
            incoming: self.machine.incoming(),
            incoming_mime: self.machine.incoming_mime().map(str::to_owned),
        };
        if self.last.as_ref() != Some(&snapshot) {
            self.last = Some(snapshot.clone());
            return self.update(RoomUpdate::Snapshot(snapshot)).await;
        }
        true
    }

    async fn update(&self, update: RoomUpdate) -> bool {
        self.updates.send(update).await.is_ok()
    }

    async fn apply(&mut self, effect: RoomEffect) -> bool {
        match effect {
            RoomEffect::OpenSignaling { socket } => self.open_signaling(socket),
            RoomEffect::CloseSignaling { socket } => {
                if let Some(s) = self.sockets.remove(&socket) {
                    // Dropping the queue ends the writer, which closes the socket.
                    s.task.abort();
                }
            }
            RoomEffect::SendSignal { socket, msg } => match self.budget.check(&msg) {
                Verdict::Send => {
                    if let Some(s) = self.sockets.get(&socket)
                        && !s.out.push(Outbound::Text(msg.to_json()))
                    {
                        self.drop_socket(socket);
                    }
                }
                Verdict::DropCandidate => {}
                Verdict::FailWebRtc => {
                    if let Some(pc) = self.current_pc {
                        self.local.push_back(RoomInput::WebRtcFailed { pc });
                    }
                }
            },
            RoomEffect::SendFrame {
                channel,
                bytes,
                notify_token,
            } => match channel.kind {
                ChannelKind::WsRelay => {
                    if let Some(s) = self.sockets.get(&channel.id)
                        && !s.out.push(Outbound::Frame {
                            bytes: bytes.0,
                            token: notify_token,
                        })
                    {
                        self.drop_socket(channel.id);
                    }
                }
                ChannelKind::DataChannel => {
                    if let Some(p) = self.peers.get(&channel.id) {
                        p.send(bytes.0, notify_token);
                    }
                }
            },
            RoomEffect::StartWebRtc {
                pc,
                initiator,
                ice_servers,
                mode,
            } => match &self.webrtc {
                Some(rtc) => {
                    self.current_pc = Some(pc);
                    let peer = rtc.start(pc, initiator, ice_servers, mode, self.inbox_poster());
                    self.peers.insert(pc, peer);
                }
                // Told it has no WebRTC, the machine never asks; if it did, it falls back.
                None => self.local.push_back(RoomInput::WebRtcFailed { pc }),
            },
            RoomEffect::ApplyRemoteSdp { pc, kind, sdp } => {
                if let Some(p) = self.peers.get(&pc) {
                    p.apply_remote_sdp(kind, sdp.0);
                }
            }
            RoomEffect::AddRemoteCandidate {
                pc,
                candidate,
                sdp_mid,
                sdp_mline_index,
            } => {
                if let Some(p) = self.peers.get(&pc) {
                    p.add_remote_candidate(candidate.0, sdp_mid, sdp_mline_index);
                }
            }
            RoomEffect::CloseWebRtc { pc } => {
                if let Some(p) = self.peers.remove(&pc) {
                    p.close();
                }
            }
            RoomEffect::ArmTimer { id, delay_ms } => {
                let generation = self.next_generation(id);
                let inbox = self.inbox.clone();
                let delay = std::time::Duration::from_millis(u64::try_from(delay_ms).unwrap_or(0));
                let task = tokio::spawn(async move {
                    tokio::time::sleep(delay).await;
                    let _ = inbox.send(Msg::Timer(id, generation)).await;
                });
                self.timers.insert(id, (generation, Some(task)));
            }
            RoomEffect::CancelTimer(id) => {
                // A timer that already fired into the queue must not count either.
                let generation = self.next_generation(id);
                self.timers.insert(id, (generation, None));
            }
            RoomEffect::ReadChunk {
                transfer,
                offset,
                length,
            } => self.job(Job::Read {
                transfer,
                offset,
                length,
            }),
            RoomEffect::WriteChunk { transfer, bytes } => self.job(Job::Write {
                transfer,
                bytes: bytes.0,
            }),
            RoomEffect::CommitSink { transfer } => self.job(Job::Commit { transfer }),
            RoomEffect::DiscardSink { transfer } => self.job(Job::Discard { transfer }),
            RoomEffect::Notify(event) => return self.update(RoomUpdate::Notice(event)).await,
            RoomEffect::ChatReceived { text } => {
                return self
                    .update(RoomUpdate::Chat(ChatEvent::Received(text.0)))
                    .await;
            }
            RoomEffect::ChatDelivered { local_id } => {
                return self
                    .update(RoomUpdate::Chat(ChatEvent::Delivered(local_id)))
                    .await;
            }
            RoomEffect::ChatFailed { local_id, reason } => {
                return self
                    .update(RoomUpdate::Chat(ChatEvent::Failed(local_id, reason)))
                    .await;
            }
        }
        true
    }

    fn next_generation(&mut self, id: TimerId) -> u64 {
        let (generation, task) = self.timers.remove(&id).unwrap_or((0, None));
        if let Some(task) = task {
            task.abort();
        }
        generation + 1
    }

    fn job(&mut self, job: Job) {
        if let Err(mpsc::error::TrySendError::Full(job) | mpsc::error::TrySendError::Closed(job)) =
            self.jobs.try_send(job)
            && let Some(input) = job.failure()
        {
            self.local.push_back(input);
        }
    }

    fn inbox_poster(&self) -> Poster {
        Poster(self.inbox.clone())
    }

    /// A socket whose queue overflowed: closed, and reported as a network failure.
    fn drop_socket(&mut self, socket: u64) {
        if let Some(s) = self.sockets.remove(&socket) {
            s.task.abort();
        }
        self.local.push_back(RoomInput::SignalingClosed {
            socket,
            cause: CloseCause::NetworkError,
        });
    }

    fn open_signaling(&mut self, id: u64) {
        let (out, out_rx) = relay::queue();
        let (drained_tx, drained) = tokio::sync::oneshot::channel();
        let endpoint = self.endpoint.clone();
        let profile = self.profile.clone();
        let poster = self.inbox_poster();
        let task = tokio::spawn(async move {
            let ws = match signaling::connect(&endpoint, &profile).await {
                Ok(ws) => ws,
                Err(e) => {
                    let cause = match e {
                        ConnectError::Http(code) => CloseCause::HttpRejected(code),
                        ConnectError::Network(_) => CloseCause::NetworkError,
                    };
                    poster
                        .post(RoomInput::SignalingClosed { socket: id, cause })
                        .await;
                    return;
                }
            };
            let (sink, mut stream) = ws.split();
            let writer_poster = poster.clone();
            let writer = tokio::spawn(async move {
                relay::write_loop(sink, out_rx, async move |token| {
                    writer_poster.post(RoomInput::FrameSent { token }).await;
                })
                .await;
                let _ = drained_tx.send(());
            });
            // Abort the writer with this task, so a closed room keeps nothing running.
            let _writer = AbortOnDrop(writer);
            poster.post(RoomInput::SignalingOpened { socket: id }).await;
            let cause = loop {
                match stream.next().await {
                    Some(Ok(Message::Text(text))) => {
                        if let Some(msg) = ServerMessage::parse(text.as_str()) {
                            poster.post(RoomInput::Server { socket: id, msg }).await;
                        }
                    }
                    Some(Ok(Message::Binary(bytes))) => {
                        poster
                            .post(RoomInput::Frame {
                                channel: ChannelRef {
                                    kind: ChannelKind::WsRelay,
                                    id,
                                },
                                bytes: Bytes(bytes.to_vec()),
                            })
                            .await;
                    }
                    Some(Ok(Message::Close(frame))) => {
                        break CloseCause::Closed(signaling::close_code(frame.as_ref()));
                    }
                    Some(Ok(_)) => {} // ping, pong: tungstenite answers pings itself
                    Some(Err(_)) | None => break CloseCause::NetworkError,
                }
            };
            poster
                .post(RoomInput::SignalingClosed { socket: id, cause })
                .await;
        });
        self.sockets.insert(id, Socket { out, task, drained });
    }

    async fn shutdown(&mut self) {
        // The tunnel first, then signaling: the peer sees the tunnel close
        // rather than a lost socket with a tunnel it must time out.
        let closing: Vec<_> = self.peers.drain().map(|(_, p)| p.closed()).collect();
        for c in closing {
            c.await;
        }
        // Closing the queue lets each writer finish what is queued, then
        // close its socket; a writer that cannot is stopped after the bound.
        let sockets: Vec<_> = self.sockets.drain().map(|(_, s)| s).collect();
        let waits: Vec<_> = sockets
            .into_iter()
            .map(|s| {
                drop(s.out);
                async move {
                    let _ = tokio::time::timeout(SOCKET_FLUSH_TIMEOUT, s.drained).await;
                    s.task.abort();
                }
            })
            .collect();
        futures_util::future::join_all(waits).await;
        for (_, (_, task)) in self.timers.drain() {
            if let Some(task) = task {
                task.abort();
            }
        }
    }
}

struct AbortOnDrop(JoinHandle<()>);

impl Drop for AbortOnDrop {
    fn drop(&mut self) {
        self.0.abort();
    }
}

/// Posts inputs into the room's queue from other tasks; waits while it is full.
#[derive(Clone, Debug)]
pub struct Poster(mpsc::Sender<Msg>);

impl Poster {
    pub async fn post(&self, input: RoomInput) {
        let _ = self.0.send(Msg::Input(input)).await;
    }

    /// From a thread that is not a Tokio task.
    pub fn post_blocking(&self, input: RoomInput) {
        let _ = self.0.blocking_send(Msg::Input(input));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn options_never_show_the_token_or_the_proxy_isolation() {
        let shown = format!(
            "{:?}",
            RoomOptions {
                profile: NetworkProfile::Tor {
                    socks: "127.0.0.1:9050".parse().unwrap(),
                    isolation: Some("isolation-secret".into()),
                },
                policy: LocalPolicy::default(),
                token: "v2.abcd.123.sig".into(),
                webrtc: None,
            }
        );
        assert!(
            !shown.contains("v2.") && !shown.contains("isolation-secret"),
            "{shown}"
        );
        assert!(shown.contains("token: \"***\""), "{shown}");
        let chat = format!(
            "{:?}",
            RoomUpdate::Chat(ChatEvent::Received("hello".into()))
        );
        assert!(!chat.contains("hello"), "{chat}");
    }

    /// Counts the jobs that reached the host's files.
    struct Counting(Arc<Mutex<u32>>);

    impl TransferIo for Counting {
        fn read(&mut self, _: u64, _: u64, length: usize) -> io::Result<Vec<u8>> {
            *self.0.lock().unwrap() += 1;
            Ok(vec![0; length])
        }
        fn write(&mut self, _: u64, _: &[u8]) -> io::Result<()> {
            *self.0.lock().unwrap() += 1;
            Ok(())
        }
        fn commit(&mut self, _: u64) -> io::Result<()> {
            *self.0.lock().unwrap() += 1;
            Ok(())
        }
        fn discard(&mut self, _: u64) -> io::Result<()> {
            *self.0.lock().unwrap() += 1;
            Ok(())
        }
    }

    #[tokio::test]
    async fn jobs_left_by_a_closed_room_never_run() {
        let count = Arc::new(Mutex::new(0));
        let io: SharedIo = Arc::new(Mutex::new(Counting(count.clone())));
        let (inbox, mut inbox_rx) = mpsc::channel(4);
        let (jobs, jobs_rx) = mpsc::channel(4);
        let worker = tokio::spawn(io_worker(io, jobs_rx, inbox));
        jobs.send(Job::Commit { transfer: 1 }).await.unwrap();
        assert!(matches!(
            inbox_rx.recv().await,
            Some(Msg::Input(RoomInput::SinkCommitted { transfer: 1 }))
        ));
        // The room closes with jobs still queued.
        drop(inbox_rx);
        for transfer in 1..=3 {
            jobs.send(Job::Discard { transfer }).await.unwrap();
        }
        drop(jobs);
        worker.await.unwrap();
        assert_eq!(*count.lock().unwrap(), 1);
    }
}
