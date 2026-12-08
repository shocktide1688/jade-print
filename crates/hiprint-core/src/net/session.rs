//! Per-connection session state: the outbound queue shared by the polling and
//! websocket transports, and the handle the application uses to emit events.

use hiprint_proto::engineio::{Payload, Version};
use std::collections::{HashMap, VecDeque};
use std::net::SocketAddr;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::sync::Notify;

/// Outbound frame queue.
///
/// Both transports drain the same queue: a polling `GET` drains it into one
/// HTTP body, while the websocket writer task drains it frame by frame. Only
/// one of them is active at a time — the websocket takes over on upgrade.
///
/// The queue is guarded by a plain [`std::sync::Mutex`] rather than a tokio one
/// so that pushing is synchronous. That matters: `success` and `successs` are
/// emitted back to back for compatibility with vue-plugin-hiprint < 0.0.56,
/// and `printerList` is expected before `clientInfo`. Emitting through
/// `tokio::spawn` would let two emits race into the queue and reorder them.
/// Nothing here holds the lock across an await.
#[derive(Clone)]
pub struct Outbox {
    inner: Arc<OutboxInner>,
}

struct OutboxInner {
    queue: Mutex<VecDeque<Payload>>,
    notify: Notify,
    closed: AtomicBool,
}

impl Outbox {
    pub fn new() -> Self {
        Outbox {
            inner: Arc::new(OutboxInner {
                queue: Mutex::new(VecDeque::new()),
                notify: Notify::new(),
                closed: AtomicBool::new(false),
            }),
        }
    }

    /// Queue a frame. Synchronous, so callers observe emit order.
    pub fn push(&self, frame: Payload) {
        if self.inner.closed.load(Ordering::SeqCst) {
            return;
        }
        self.inner
            .queue
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .push_back(frame);
        self.inner.notify.notify_waiters();
    }

    /// Take everything currently queued.
    pub fn drain(&self) -> Vec<Payload> {
        let mut q = self
            .inner
            .queue
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        q.drain(..).collect()
    }

    pub fn is_empty(&self) -> bool {
        self.inner
            .queue
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .is_empty()
    }

    /// Wait until something is queued, the outbox closes, or `timeout` elapses.
    /// Returns whether anything is queued.
    pub async fn wait_for_data(&self, timeout: Duration) -> bool {
        if !self.is_empty() {
            return true;
        }
        let notified = self.inner.notify.notified();
        tokio::select! {
            _ = notified => {}
            _ = tokio::time::sleep(timeout) => {}
        }
        !self.is_empty()
    }

    pub fn close(&self) {
        self.inner.closed.store(true, Ordering::SeqCst);
        self.inner.notify.notify_waiters();
    }

    pub fn is_closed(&self) -> bool {
        self.inner.closed.load(Ordering::SeqCst)
    }
}

impl Default for Outbox {
    fn default() -> Self {
        Outbox::new()
    }
}

/// What the application gets to see and emit on.
#[derive(Clone)]
pub struct SessionCtx {
    /// The engine.io session id. Distinct from the socket.io sid that v3/v4
    /// clients see in the `0{"sid":...}` connect reply.
    pub sid: String,
    pub version: Version,
    pub outbox: Outbox,
    pub query: HashMap<String, String>,
    pub remote: Option<SocketAddr>,
    /// Set once the socket.io CONNECT packet has been accepted.
    pub connected: Arc<AtomicBool>,
}

impl SessionCtx {
    /// The socket.io-level session id reported to v3/v4 clients.
    pub fn socket_sid(&self) -> String {
        self.sid.clone()
    }

    pub fn is_connected(&self) -> bool {
        self.connected.load(Ordering::SeqCst)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::net::Emitter;
    use hiprint_proto::socketio::Value;

    #[test]
    fn pushes_preserve_call_order() {
        let outbox = Outbox::new();
        for i in 0..100 {
            outbox.push(Payload::Text(i.to_string()));
        }
        let drained = outbox.drain();
        let order: Vec<String> = drained
            .iter()
            .map(|f| match f {
                Payload::Text(t) => t.clone(),
                Payload::Binary(b) => String::from_utf8_lossy(b).into_owned(),
            })
            .collect();
        let expected: Vec<String> = (0..100).map(|i| i.to_string()).collect();
        assert_eq!(order, expected);
    }

    #[test]
    fn header_and_attachments_stay_adjacent() {
        let ctx = SessionCtx {
            sid: "s".into(),
            version: Version::V4,
            outbox: Outbox::new(),
            query: HashMap::new(),
            remote: None,
            connected: Arc::new(AtomicBool::new(true)),
        };
        ctx.emit(
            "render-jpeg-success",
            vec![Value::Object(
                [("buffer".to_string(), Value::Binary(vec![1, 2, 3]))]
                    .into_iter()
                    .collect(),
            )],
        );
        let frames = ctx.outbox.drain();
        assert_eq!(frames.len(), 2, "header plus one attachment");
        assert!(matches!(frames[0], Payload::Text(_)));
        assert_eq!(frames[1], Payload::Binary(vec![1, 2, 3]));
    }

    #[test]
    fn closed_outbox_drops_pushes() {
        let outbox = Outbox::new();
        outbox.close();
        outbox.push(Payload::Text("x".into()));
        assert!(outbox.is_empty());
        assert!(outbox.is_closed());
    }

    #[test]
    fn drain_empties_the_queue() {
        let outbox = Outbox::new();
        outbox.push(Payload::Text("a".into()));
        assert_eq!(outbox.drain().len(), 1);
        assert!(outbox.drain().is_empty());
    }
}
