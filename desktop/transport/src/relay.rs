//! What leaves on the signaling socket, in order: the JSON of the signaling
//! messages and the binary frames of the WebSocket relay.
//!
//! The queue is unbounded in count, so the room loop never waits on it, but
//! capped in bytes: the room machine keeps only a credit window of frames in
//! flight, so a queue past [`MAX_QUEUED_BYTES`] means a socket that is not
//! draining, and that socket is closed.

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use futures_util::SinkExt;
use futures_util::stream::SplitSink;
use tokio::sync::mpsc;
use tokio_tungstenite::tungstenite::Message;

use crate::signaling::WsStream;

pub const MAX_QUEUED_BYTES: usize = 16 * 1024 * 1024;

pub enum Outbound {
    Text(String),
    Frame { bytes: Vec<u8>, token: Option<u64> },
}

/// Lengths only: the text is signaling JSON (SDP, candidates, the token).
impl std::fmt::Debug for Outbound {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Text(t) => write!(f, "Text({} bytes)", t.len()),
            Self::Frame { bytes, token } => write!(f, "Frame({} bytes, {token:?})", bytes.len()),
        }
    }
}

impl Outbound {
    fn len(&self) -> usize {
        match self {
            Self::Text(t) => t.len(),
            Self::Frame { bytes, .. } => bytes.len(),
        }
    }
}

/// The sending half, held by the room loop.
#[derive(Debug, Clone)]
pub struct OutQueue {
    tx: mpsc::UnboundedSender<Outbound>,
    queued: Arc<AtomicUsize>,
}

/// The receiving half, held by the writer.
#[derive(Debug)]
pub struct OutReceiver {
    rx: mpsc::UnboundedReceiver<Outbound>,
    queued: Arc<AtomicUsize>,
}

pub fn queue() -> (OutQueue, OutReceiver) {
    let (tx, rx) = mpsc::unbounded_channel();
    let queued = Arc::new(AtomicUsize::new(0));
    (
        OutQueue {
            tx,
            queued: queued.clone(),
        },
        OutReceiver { rx, queued },
    )
}

impl OutQueue {
    /// False if the socket is gone or the queue is over its cap.
    pub fn push(&self, msg: Outbound) -> bool {
        let n = msg.len();
        if self.queued.fetch_add(n, Ordering::AcqRel) + n > MAX_QUEUED_BYTES {
            self.queued.fetch_sub(n, Ordering::AcqRel);
            return false;
        }
        if self.tx.send(msg).is_err() {
            self.queued.fetch_sub(n, Ordering::AcqRel);
            return false;
        }
        true
    }
}

impl OutReceiver {
    pub async fn recv(&mut self) -> Option<Outbound> {
        let msg = self.rx.recv().await?;
        self.queued.fetch_sub(msg.len(), Ordering::AcqRel);
        Some(msg)
    }
}

/// Sends until the queue's sender is dropped (then closes the socket) or the
/// socket fails. `sent` is called with each frame's token once the frame has
/// been written to the TCP socket: the relay's backpressure reaches the
/// machine through it.
pub async fn write_loop(
    mut sink: SplitSink<WsStream, Message>,
    mut out: OutReceiver,
    mut sent: impl AsyncFnMut(u64),
) {
    while let Some(msg) = out.recv().await {
        let (message, token) = match msg {
            Outbound::Text(t) => (Message::text(t), None),
            Outbound::Frame { bytes, token } => (Message::binary(bytes), token),
        };
        if sink.send(message).await.is_err() {
            return;
        }
        if let Some(token) = token {
            sent(token).await;
        }
    }
    let _ = sink.close().await;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn the_byte_cap_refuses_and_draining_frees_it() {
        let (q, mut r) = queue();
        let big = || Outbound::Frame {
            bytes: vec![0; MAX_QUEUED_BYTES / 2],
            token: None,
        };
        assert!(q.push(big()));
        assert!(q.push(big()));
        assert!(!q.push(Outbound::Text("x".into())));
        r.recv().await.unwrap();
        assert!(q.push(Outbound::Text("x".into())));
        drop(r);
        assert!(!q.push(Outbound::Text("x".into())));
    }

    #[test]
    fn debug_shows_lengths_not_contents() {
        let shown = format!(
            "{:?} {:?}",
            Outbound::Text(r#"{"type":"join","token":"v2.secret"}"#.into()),
            Outbound::Frame {
                bytes: b"plain".to_vec(),
                token: Some(3)
            }
        );
        assert_eq!(shown, "Text(35 bytes) Frame(5 bytes, Some(3))");
    }
}
