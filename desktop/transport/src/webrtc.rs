//! One WebRTC peer connection and its single DataChannel, on webrtc-rs.
//!
//! The initiator creates the DataChannel (`"darkdrop"`, ordered) and the
//! offer; the responder waits for the offer and answers. Everything the peer
//! does is posted to the room loop as a [`RoomInput`]; the loop's commands
//! reach it through [`PeerHandle`]. A room in Tor mode has no [`RtcSupport`],
//! so none of this exists there.

use std::sync::Arc;
use std::time::Instant;

use bytes::BytesMut;
use protocol::candidates::IceMode;
use protocol::constants::HIGH_WATER;
use protocol::room::{Bytes, ChannelKind, ChannelRef, Hidden, PcState, RoomInput, SdpKind};
use protocol::signaling::IceServer;
use tokio::sync::mpsc;
use tokio::task::JoinHandle;
use webrtc::data_channel::{DataChannel, DataChannelEvent, RTCDataChannelInit};
use webrtc::peer_connection::{
    PeerConnection, PeerConnectionBuilder, PeerConnectionEventHandler, RTCConfigurationBuilder,
    RTCIceCandidateInit, RTCIceCandidateType, RTCIceServer, RTCIceTransportPolicy,
    RTCPeerConnectionIceEvent, RTCPeerConnectionState, RTCSessionDescription, RTCStatsReportEntry,
    StatsSelector,
};

use crate::ice_filter;
use crate::relay::{self, OutQueue, OutReceiver, Outbound};
use crate::runner::Poster;

pub const DATA_CHANNEL_LABEL: &str = "darkdrop";
/// Remote candidates held until the remote description is set (the server
/// forwards at most 200 per pairing).
pub const MAX_PENDING_CANDIDATES: usize = 200;
/// How long a closing connection may take to say goodbye.
pub const CLOSE_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(3);
/// The part of [`CLOSE_TIMEOUT`] given to writing out queued frames, so the
/// connection itself is still closed when they cannot be.
const FLUSH_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(2);

/// What a room needs to run WebRTC: where to bind its UDP sockets.
#[derive(Debug, Clone)]
pub struct RtcSupport {
    pub udp_addrs: Vec<String>,
}

impl Default for RtcSupport {
    fn default() -> Self {
        Self {
            udp_addrs: vec!["0.0.0.0:0".to_owned()],
        }
    }
}

enum Command {
    RemoteSdp(SdpKind, String),
    RemoteCandidate(RTCIceCandidateInit),
}

/// The room loop's side of one peer connection.
#[derive(Debug)]
pub struct PeerHandle {
    commands: mpsc::UnboundedSender<Command>,
    frames: OutQueue,
    task: JoinHandle<()>,
}

impl std::fmt::Debug for Command {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::RemoteSdp(..) => "RemoteSdp(***)",
            Self::RemoteCandidate(_) => "RemoteCandidate(***)",
        })
    }
}

impl PeerHandle {
    pub fn apply_remote_sdp(&self, kind: SdpKind, sdp: String) {
        let _ = self.commands.send(Command::RemoteSdp(kind, sdp));
    }

    pub fn add_remote_candidate(
        &self,
        candidate: String,
        sdp_mid: Option<String>,
        sdp_mline_index: Option<u16>,
    ) {
        let _ = self
            .commands
            .send(Command::RemoteCandidate(RTCIceCandidateInit {
                candidate,
                sdp_mid,
                sdp_mline_index,
                ..Default::default()
            }));
    }

    /// Frames leave in order; the token is posted back once the DataChannel
    /// has taken the frame (it waits above the high-water mark).
    pub fn send(&self, bytes: Vec<u8>, token: Option<u64>) {
        // Over the cap the channel is not draining: the frame is dropped, and
        // the machine's watchdog ends the transfer.
        let _ = self.frames.push(Outbound::Frame { bytes, token });
    }

    /// After this, no event of this peer is delivered. The connection closes
    /// in the background (the DataChannel's close reaches the peer).
    pub fn close(self) {
        tokio::spawn(self.closed());
    }

    /// Closes the connection and waits, at most [`CLOSE_TIMEOUT`], for the
    /// close to be sent: a process about to exit uses this, so the peer learns
    /// at once that the tunnel is gone instead of waiting for ICE to time out.
    pub async fn closed(self) {
        // Dropping the frame queue lets the writer finish what is queued;
        // dropping the command queue makes the task flush and close.
        drop(self.frames);
        drop(self.commands);
        let mut task = self.task;
        if tokio::time::timeout(CLOSE_TIMEOUT, &mut task)
            .await
            .is_err()
        {
            task.abort();
        }
    }
}

impl RtcSupport {
    pub(crate) fn start(
        &self,
        pc: u64,
        initiator: bool,
        ice_servers: Vec<IceServer>,
        mode: IceMode,
        poster: Poster,
    ) -> PeerHandle {
        let (commands, commands_rx) = mpsc::unbounded_channel();
        let (frames, frames_rx) = relay::queue();
        let udp_addrs = self.udp_addrs.clone();
        let task = tokio::spawn(async move {
            let failed = poster.clone();
            let session = Session {
                pc,
                initiator,
                mode,
                poster,
            };
            if session
                .run(udp_addrs, ice_servers, commands_rx, frames_rx)
                .await
                .is_err()
            {
                failed.post(RoomInput::WebRtcFailed { pc }).await;
            }
        });
        PeerHandle {
            commands,
            frames,
            task,
        }
    }
}

struct Session {
    pc: u64,
    initiator: bool,
    mode: IceMode,
    poster: Poster,
}

struct Handler {
    pc: u64,
    mode: IceMode,
    poster: Poster,
    channels: mpsc::Sender<Arc<dyn DataChannel>>,
    states: mpsc::UnboundedSender<RTCPeerConnectionState>,
}

#[async_trait::async_trait]
impl PeerConnectionEventHandler for Handler {
    async fn on_ice_candidate(&self, event: RTCPeerConnectionIceEvent) {
        let Ok(init) = event.candidate.to_json() else {
            return;
        };
        if !ice_filter::local_allowed(&init.candidate, self.mode) {
            return;
        }
        self.poster
            .post(RoomInput::LocalCandidate {
                pc: self.pc,
                candidate: Hidden(init.candidate),
                // One m-section: its index names it for every browser.
                sdp_mid: None,
                sdp_mline_index: Some(0),
            })
            .await;
    }

    async fn on_connection_state_change(&self, state: RTCPeerConnectionState) {
        let _ = self.states.send(state);
    }

    async fn on_data_channel(&self, channel: Arc<dyn DataChannel>) {
        if let Err(error) = self.channels.try_send(channel) {
            let _ = error.into_inner().close().await;
        }
    }
}

type Failure = ();

impl Session {
    async fn run(
        self,
        udp_addrs: Vec<String>,
        ice_servers: Vec<IceServer>,
        mut commands: mpsc::UnboundedReceiver<Command>,
        frames: OutReceiver,
    ) -> Result<(), Failure> {
        let (channels_tx, mut channels) = mpsc::channel(1);
        let (states_tx, mut states) = mpsc::unbounded_channel();
        let servers = ice_servers
            .into_iter()
            .map(|s| RTCIceServer {
                urls: s.urls,
                username: s.username.unwrap_or_default(),
                credential: s.credential.unwrap_or_default(),
            })
            .collect();
        let config = RTCConfigurationBuilder::new()
            .with_ice_servers(servers)
            .with_ice_transport_policy(match self.mode {
                IceMode::All => RTCIceTransportPolicy::All,
                IceMode::Relay => RTCIceTransportPolicy::Relay,
            })
            .build();
        let pc = PeerConnectionBuilder::new()
            .with_configuration(config)
            .with_handler(Arc::new(Handler {
                pc: self.pc,
                mode: self.mode,
                poster: self.poster.clone(),
                channels: channels_tx.clone(),
                states: states_tx,
            }))
            .with_udp_addrs(udp_addrs)
            // As the page does: above 1 MiB not yet sent, the sender waits.
            .with_data_channel_send_buffer_limit(HIGH_WATER as usize)
            .build()
            .await
            .map_err(drop)?;

        if self.initiator {
            let started: Result<(), Failure> = async {
                let channel = pc
                    .create_data_channel(
                        DATA_CHANNEL_LABEL,
                        Some(RTCDataChannelInit {
                            ordered: true,
                            ..Default::default()
                        }),
                    )
                    .await
                    .map_err(drop)?;
                if let Err(error) = channels_tx.try_send(channel) {
                    let _ = error.into_inner().close().await;
                }
                let offer = pc.create_offer(None).await.map_err(drop)?;
                pc.set_local_description(offer.clone())
                    .await
                    .map_err(drop)?;
                self.post_sdp(SdpKind::Offer, offer.sdp).await;
                Ok(())
            }
            .await;
            // A connection that failed to start is closed all the same.
            if started.is_err() {
                let _ = pc.close().await;
                return started;
            }
        }

        let mut frames = Some(frames);
        let mut tasks: Vec<AbortOnDrop> = Vec::new();
        let mut writer: Option<(AbortOnDrop, Arc<dyn DataChannel>)> = None;
        let mut pending: Vec<RTCIceCandidateInit> = Vec::new();
        let mut remote_set = false;
        let result = loop {
            tokio::select! {
                command = commands.recv() => match command {
                    None => break Ok(()),
                    Some(Command::RemoteSdp(kind, sdp)) => {
                        if self.remote_sdp(&pc, kind, sdp).await.is_err() {
                            break Err(());
                        }
                        remote_set = true;
                        for c in pending.drain(..) {
                            let _ = pc.add_ice_candidate(c).await;
                        }
                    }
                    Some(Command::RemoteCandidate(c)) => {
                        if remote_set {
                            let _ = pc.add_ice_candidate(c).await;
                        } else if pending.len() < MAX_PENDING_CANDIDATES {
                            pending.push(c);
                        }
                    }
                },
                Some(channel) = channels.recv() => {
                    if let Some(frames) = frames.take() {
                        tasks.push(AbortOnDrop(tokio::spawn(read_loop(self.pc, channel.clone(), self.poster.clone()))));
                        let send = tokio::spawn(send_loop(channel.clone(), frames, self.poster.clone()));
                        writer = Some((AbortOnDrop(send), channel));
                    } else {
                        let _ = channel.close().await;
                    }
                }
                Some(state) = states.recv() => {
                    let mapped = match state {
                        RTCPeerConnectionState::Connected => Some(PcState::Connected),
                        RTCPeerConnectionState::Disconnected => Some(PcState::Disconnected),
                        RTCPeerConnectionState::Failed => Some(PcState::Failed),
                        _ => None,
                    };
                    if let Some(state) = mapped {
                        self.poster.post(RoomInput::PeerConnectionState { pc: self.pc, state }).await;
                    }
                    if state == RTCPeerConnectionState::Connected {
                        let relay = selected_route_is_relay(&pc).await;
                        self.poster.post(RoomInput::SelectedRoute { pc: self.pc, relay }).await;
                    }
                }
            }
        };
        if result.is_ok()
            && let Some((send, channel)) = writer.as_mut()
        {
            let _ = tokio::time::timeout(FLUSH_TIMEOUT, flush(&mut send.0, channel.as_ref())).await;
        }
        drop(writer);
        drop(tasks);
        let _ = pc.close().await;
        result
    }

    async fn post_sdp(&self, kind: SdpKind, sdp: String) {
        self.poster
            .post(RoomInput::LocalSdp {
                pc: self.pc,
                kind,
                sdp: Hidden(sdp),
            })
            .await;
    }

    async fn remote_sdp(
        &self,
        pc: &impl PeerConnection,
        kind: SdpKind,
        sdp: String,
    ) -> Result<(), Failure> {
        let desc = match kind {
            SdpKind::Offer => RTCSessionDescription::offer(sdp),
            SdpKind::Answer => RTCSessionDescription::answer(sdp),
        }
        .map_err(drop)?;
        pc.set_remote_description(desc).await.map_err(drop)?;
        if kind == SdpKind::Offer {
            let answer = pc.create_answer(None).await.map_err(drop)?;
            pc.set_local_description(answer.clone())
                .await
                .map_err(drop)?;
            self.post_sdp(SdpKind::Answer, answer.sdp).await;
        }
        Ok(())
    }
}

async fn read_loop(pc: u64, channel: Arc<dyn DataChannel>, poster: Poster) {
    let me = ChannelRef {
        kind: ChannelKind::DataChannel,
        id: pc,
    };
    while let Some(event) = channel.poll().await {
        match event {
            DataChannelEvent::OnOpen => poster.post(RoomInput::DataChannelOpened { pc }).await,
            DataChannelEvent::OnMessage(msg) if !msg.is_string => {
                poster
                    .post(RoomInput::Frame {
                        channel: me,
                        bytes: Bytes(msg.data.to_vec()),
                    })
                    .await;
            }
            DataChannelEvent::OnClose => break,
            _ => {}
        }
    }
    poster.post(RoomInput::DataChannelClosed { pc }).await;
}

/// On a clean close: the frames still queued (the last one may be an abort the
/// peer must see) are written, and the DataChannel is given time to put them
/// on the wire before the connection closes. The caller bounds the wait
/// ([`FLUSH_TIMEOUT`]). A channel that cannot report what is outstanding is
/// closed: nothing more can leave it, so there is nothing to wait for.
async fn flush(send: &mut JoinHandle<()>, channel: &dyn DataChannel) {
    let _ = send.await;
    while channel.outstanding_bytes().await.unwrap_or(0) > 0 {
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }
}

async fn send_loop(channel: Arc<dyn DataChannel>, mut frames: OutReceiver, poster: Poster) {
    while let Some(frame) = frames.recv().await {
        let Outbound::Frame { bytes, token } = frame else {
            continue;
        };
        // Waits while more than the send-buffer limit is outstanding.
        if channel.send(BytesMut::from(&bytes[..])).await.is_err() {
            return;
        }
        if let Some(token) = token {
            poster.post(RoomInput::FrameSent { token }).await;
        }
    }
}

/// Whether the selected candidate pair goes through TURN; None if unknown.
async fn selected_route_is_relay(pc: &impl PeerConnection) -> Option<bool> {
    let report = pc.get_stats(Instant::now(), StatsSelector::None).await;
    let pair_id = report.iter().find_map(|e| match e {
        RTCStatsReportEntry::Transport(t) if !t.selected_candidate_pair_id.is_empty() => {
            Some(t.selected_candidate_pair_id.clone())
        }
        _ => None,
    })?;
    let Some(RTCStatsReportEntry::IceCandidatePair(pair)) = report.get(&pair_id) else {
        return None;
    };
    let is_relay = |id: &str| match report.get(id) {
        Some(RTCStatsReportEntry::LocalCandidate(c) | RTCStatsReportEntry::RemoteCandidate(c)) => {
            Some(c.candidate_type == RTCIceCandidateType::Relay)
        }
        _ => None,
    };
    Some(is_relay(&pair.local_candidate_id)? || is_relay(&pair.remote_candidate_id)?)
}

struct AbortOnDrop(JoinHandle<()>);

impl Drop for AbortOnDrop {
    fn drop(&mut self) {
        self.0.abort();
    }
}
