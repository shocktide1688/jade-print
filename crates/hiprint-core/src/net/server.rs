//! The local socket.io server.
//!
//! Speaks both Engine.IO v3 (socket.io-client 2.x) and v4 (3.x/4.x) over
//! polling and websocket, because the installed base of `vue-plugin-hiprint`
//! spans all three client majors.
//!
//! Handshake and framing live in [`hiprint_proto`]; this module owns the
//! transport plumbing: session registry, long polling, websocket upgrade
//! probing, keepalive, and dispatch into the [`EventHandler`].

use super::codec::{Fed, Reassembler};
use super::emitter::Emitter;
use super::handler::EventHandler;
use super::session::{Outbox, SessionCtx};
use axum::body::Body;
use axum::extract::ws::{Message, WebSocket, WebSocketUpgrade};
use axum::extract::{DefaultBodyLimit, FromRequestParts, Request, State};
use axum::http::{HeaderMap, HeaderValue, Method, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::any;
use axum::Router;
use futures_util::{SinkExt, StreamExt};
use hiprint_proto::engineio::{self, Handshake, Packet as EiPacket, Payload, Version};
use hiprint_proto::socketio::{self, Packet as SiPacket, Value};
use std::collections::HashMap;
use std::net::SocketAddr;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::sync::{mpsc, Mutex, Notify, RwLock};

#[derive(Debug, Clone)]
pub struct ServerConfig {
    /// How often the server pings (v4) or expects a client ping (v3).
    pub ping_interval: Duration,
    /// How long a peer may stay silent before the session is dropped.
    pub ping_timeout: Duration,
    /// Advertised `maxPayload` and the accepted request body size.
    pub max_payload: u64,
    /// How long a polling GET waits for outbound data before returning.
    pub long_poll_timeout: Duration,
}

impl Default for ServerConfig {
    fn default() -> Self {
        ServerConfig {
            // Matches the Electron client's pingInterval / pingTimeout.
            ping_interval: Duration::from_millis(10_000),
            ping_timeout: Duration::from_millis(5_000),
            // The Electron client advertised 10 GB, which is not a bound any
            // real machine can honour. 512 MB comfortably covers the largest
            // blob_pdf / template payloads while staying memory-safe.
            max_payload: 512 * 1024 * 1024,
            long_poll_timeout: Duration::from_secs(20),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Transport {
    Polling,
    WebSocket,
}

#[derive(Clone)]
struct SessionEntry {
    ctx: SessionCtx,
    transport: Arc<Mutex<Transport>>,
    last_pong: Arc<Mutex<Instant>>,
}

pub struct Server<H: EventHandler> {
    handler: Arc<H>,
    config: ServerConfig,
    sessions: Arc<RwLock<HashMap<String, SessionEntry>>>,
}

impl<H: EventHandler> Server<H> {
    pub fn new(handler: H, config: ServerConfig) -> Arc<Self> {
        Arc::new(Server {
            handler: Arc::new(handler),
            config,
            sessions: Arc::new(RwLock::new(HashMap::new())),
        })
    }

    pub fn router(self: &Arc<Self>) -> Router {
        let limit = usize::try_from(self.config.max_payload).unwrap_or(usize::MAX);
        Router::new()
            // socket.io clients use both `/socket.io/` and `/socket.io`.
            .route("/socket.io/", any(Self::dispatch))
            .route("/socket.io", any(Self::dispatch))
            .layer(DefaultBodyLimit::max(limit))
            .with_state(self.clone())
    }

    pub fn session_count(&self) -> usize {
        // Cheap enough for the UI's connection counter; the lock is never held
        // across an await.
        self.sessions.try_read().map(|s| s.len()).unwrap_or(0)
    }

    async fn dispatch(State(server): State<Arc<Self>>, req: Request) -> Response {
        let method = req.method().clone();
        let (mut parts, body) = req.into_parts();
        let query = parse_query(parts.uri.query().unwrap_or(""));
        tracing::debug!(%method, ?query, "incoming request");
        let origin = parts
            .headers
            .get(axum::http::header::ORIGIN)
            .and_then(|v| v.to_str().ok())
            .map(|s| s.to_string());
        let remote = parts
            .extensions
            .get::<axum::extract::ConnectInfo<SocketAddr>>()
            .map(|ci| ci.0);

        if method == Method::OPTIONS {
            return cors(StatusCode::OK, String::new(), origin.as_deref());
        }

        let Some(version) = query.get("EIO").and_then(|v| Version::from_query(v)) else {
            return cors(
                StatusCode::BAD_REQUEST,
                "Unsupported protocol version".into(),
                origin.as_deref(),
            );
        };
        let transport = query.get("transport").map(String::as_str).unwrap_or("polling");

        if transport == "websocket" {
            if method != Method::GET {
                return cors(
                    StatusCode::BAD_REQUEST,
                    "websocket transport requires GET".into(),
                    origin.as_deref(),
                );
            }
            let ws = match WebSocketUpgrade::from_request_parts(&mut parts, &()).await {
                Ok(ws) => ws,
                Err(rejection) => return rejection.into_response(),
            };
            let sid = query.get("sid").cloned();
            let server2 = server.clone();
            let query2 = query.clone();
            return ws
                .on_upgrade(move |socket| {
                    server2.handle_websocket(socket, version, sid, query2, remote)
                })
                .into_response();
        }

        match method {
            Method::GET => server.handle_poll_get(version, &query, origin.as_deref()).await,
            Method::POST => {
                let bytes = match axum::body::to_bytes(body, server.config.max_payload as usize).await
                {
                    Ok(b) => b,
                    Err(_) => {
                        return cors(
                            StatusCode::PAYLOAD_TOO_LARGE,
                            "Payload too large".into(),
                            origin.as_deref(),
                        )
                    }
                };
                let text = String::from_utf8_lossy(&bytes).into_owned();
                server
                    .handle_poll_post(version, &query, &text, origin.as_deref())
                    .await
            }
            _ => cors(
                StatusCode::METHOD_NOT_ALLOWED,
                "Method not allowed".into(),
                origin.as_deref(),
            ),
        }
    }

    /// Build the handshake body.
    ///
    /// `upgrades` must only be advertised when the handshake happened over
    /// polling. A client that connected straight over websocket has nothing to
    /// upgrade to; if we claim otherwise it probes anyway, receives the probe
    /// pong, sets `engine.upgrading = true` and then blocks forever waiting to
    /// pause a transport that cannot pause — which silently wedges its write
    /// buffer so every later event is never sent.
    fn handshake(&self, sid: &str, version: Version, allow_upgrades: bool) -> String {
        Handshake {
            sid: sid.to_string(),
            upgrades: if allow_upgrades {
                vec!["websocket".to_string()]
            } else {
                Vec::new()
            },
            ping_interval: u32::try_from(self.config.ping_interval.as_millis())
                .unwrap_or(10_000),
            ping_timeout: u32::try_from(self.config.ping_timeout.as_millis()).unwrap_or(5_000),
            max_payload: Some(self.config.max_payload),
        }
        .to_json(version)
    }

    async fn create_session(
        self: &Arc<Self>,
        version: Version,
        query: HashMap<String, String>,
        remote: Option<SocketAddr>,
    ) -> SessionEntry {
        let sid = uuid::Uuid::now_v7().simple().to_string();
        let entry = SessionEntry {
            ctx: SessionCtx {
                sid: sid.clone(),
                version,
                outbox: Outbox::new(),
                query,
                remote,
                connected: Arc::new(AtomicBool::new(false)),
            },
            transport: Arc::new(Mutex::new(Transport::Polling)),
            last_pong: Arc::new(Mutex::new(Instant::now())),
        };
        self.sessions.write().await.insert(sid, entry.clone());
        self.spawn_keepalive(entry.clone());
        entry
    }

    fn spawn_keepalive(self: &Arc<Self>, entry: SessionEntry) {
        let version = entry.ctx.version;
        let outbox = entry.ctx.outbox.clone();
        let last_pong = entry.last_pong.clone();
        let sid = entry.ctx.sid.clone();
        let sessions = self.sessions.clone();
        let interval = self.config.ping_interval;
        let timeout = self.config.ping_timeout;

        tokio::spawn(async move {
            let mut ticker = tokio::time::interval(interval);
            // The first tick fires immediately; skip it so a fresh session is
            // not pinged before it has done anything.
            ticker.tick().await;
            loop {
                ticker.tick().await;
                if outbox.is_closed() {
                    break;
                }
                match version {
                    Version::V4 => {
                        // v4: the server pings, the client must pong.
                        let sent_at = Instant::now();
                        outbox.push(EiPacket::Ping(None).encode());
                        tokio::time::sleep(timeout).await;
                        let pong_at = *last_pong.lock().await;
                        if pong_at < sent_at {
                            tracing::debug!(sid = %sid, "no pong within timeout, closing");
                            outbox.close();
                            break;
                        }
                    }
                    Version::V3 => {
                        // v3: the client pings and we answer in the read path,
                        // so here we only reap sessions that went quiet.
                        let seen = *last_pong.lock().await;
                        if seen.elapsed() > interval + timeout {
                            tracing::debug!(sid = %sid, "idle beyond ping window, closing");
                            outbox.close();
                            break;
                        }
                    }
                }
            }
            sessions.write().await.remove(&sid);
        });
    }

    async fn handle_poll_get(
        self: &Arc<Self>,
        version: Version,
        query: &HashMap<String, String>,
        origin: Option<&str>,
    ) -> Response {
        let Some(sid) = query.get("sid") else {
            // Handshake.
            let entry = self.create_session(version, query.clone(), None).await;
            let open = EiPacket::Open(self.handshake(&entry.ctx.sid, version, true));
            let body = engineio::encode_payload(version, &[open]);
            // v2 clients never send CONNECT for `/`, so establish it now. The
            // reply lands in the outbox and is picked up by the next poll.
            if version == Version::V3 {
                self.establish(&entry, socketio::DEFAULT_NS.to_string(), None)
                    .await;
            }
            return cors(StatusCode::OK, body, origin);
        };

        let Some(entry) = self.sessions.read().await.get(sid).cloned() else {
            return cors(StatusCode::BAD_REQUEST, "Session ID unknown".into(), origin);
        };

        // Once the websocket has taken over, release any polling request with a
        // noop so the client's polling transport can shut down cleanly.
        if *entry.transport.lock().await == Transport::WebSocket {
            let body = engineio::encode_payload(version, &[EiPacket::Noop]);
            return cors(StatusCode::OK, body, origin);
        }

        entry
            .ctx
            .outbox
            .wait_for_data(self.config.long_poll_timeout)
            .await;
        let frames = entry.ctx.outbox.drain();
        let body = engineio::encode_frames(version, &frames);
        cors(StatusCode::OK, body, origin)
    }

    async fn handle_poll_post(
        self: &Arc<Self>,
        version: Version,
        query: &HashMap<String, String>,
        body: &str,
        origin: Option<&str>,
    ) -> Response {
        let Some(sid) = query.get("sid") else {
            return cors(StatusCode::BAD_REQUEST, "Session ID unknown".into(), origin);
        };
        let Some(entry) = self.sessions.read().await.get(sid).cloned() else {
            return cors(StatusCode::BAD_REQUEST, "Session ID unknown".into(), origin);
        };

        *entry.last_pong.lock().await = Instant::now();

        let frames = match engineio::decode_frames(version, body) {
            Ok(f) => f,
            Err(e) => {
                tracing::warn!(sid = %sid, error = %e, body = %truncate(body), "malformed polling payload");
                return cors(StatusCode::BAD_REQUEST, "Bad payload".into(), origin);
            }
        };
        tracing::debug!(sid = %sid, count = frames.len(), body = %truncate(body), "poll post");

        let mut re = Reassembler::new();
        for frame in frames {
            if let Err(e) = self.consume_frame(&entry, &mut re, frame, None).await {
                tracing::warn!(sid = %sid, error = %e, "frame rejected");
            }
        }

        cors(StatusCode::OK, "ok".into(), origin)
    }

    /// Feed one engine.io frame into the socket.io layer.
    ///
    /// `direct` is the websocket sink, used for replies that must not travel
    /// over polling while an upgrade probe is in flight.
    async fn consume_frame(
        self: &Arc<Self>,
        entry: &SessionEntry,
        re: &mut Reassembler,
        frame: Payload,
        direct: Option<&mpsc::UnboundedSender<Payload>>,
    ) -> hiprint_proto::Result<()> {
        *entry.last_pong.lock().await = Instant::now();
        let fed = re.feed(frame)?;
        tracing::debug!(sid = %entry.ctx.sid, ?fed, "frame in");
        match fed {
            Fed::SocketIo(packet) => self.handle_socketio(entry, packet).await,
            Fed::Engine(EiPacket::Ping(data)) => {
                // v3 clients ping us; v4 clients only ping during a websocket
                // upgrade probe. Answering both is correct and harmless.
                let reply = EiPacket::Pong(data).encode();
                match direct {
                    Some(tx) => {
                        let _ = tx.send(reply);
                    }
                    None => entry.ctx.outbox.push(reply),
                }
            }
            Fed::Engine(EiPacket::Pong(_)) => {}
            Fed::Engine(EiPacket::Upgrade) => {
                *entry.transport.lock().await = Transport::WebSocket;
                // Release a long-polling GET so the client can drop polling.
                entry.ctx.outbox.push(EiPacket::Noop.encode());
            }
            Fed::Engine(EiPacket::Close) => {
                entry.ctx.outbox.close();
            }
            Fed::Engine(_) => {}
            Fed::AttachmentPending => {}
        }
        Ok(())
    }

    /// Complete the socket.io handshake.
    ///
    /// socket.io v2 clients never send a CONNECT packet for the default
    /// namespace — their `onopen` only writes one when `nsp !== '/'` — so the
    /// server has to establish the namespace itself as soon as the engine.io
    /// connection opens. v3/v4 clients do send CONNECT, carrying handshake auth
    /// in its payload. Both end up here.
    async fn establish(&self, entry: &SessionEntry, ns: String, auth: Option<Value>) {
        if entry.ctx.is_connected() {
            return;
        }
        if let Err(err) = self.handler.authorize(&entry.ctx, auth.as_ref()).await {
            tracing::warn!(sid = %entry.ctx.sid, "handshake rejected: {}", err.message);
            entry.ctx.emit_packet(SiPacket::ConnectError {
                ns,
                payload: connect_error_payload(&err),
            });
            entry.ctx.outbox.close();
            return;
        }
        entry.ctx.connected.store(true, Ordering::SeqCst);
        // socket.io v2 (EIO3) expects a bare `0`; v3/v4 expect the sid.
        let reply_payload = match entry.ctx.version {
            Version::V3 => None,
            Version::V4 => Some(Value::Object(
                [("sid".to_string(), Value::String(entry.ctx.socket_sid()))]
                    .into_iter()
                    .collect(),
            )),
        };
        entry.ctx.emit_packet(SiPacket::Connect {
            ns,
            payload: reply_payload,
        });
        self.handler.on_connect(&entry.ctx).await;
    }

    async fn handle_socketio(&self, entry: &SessionEntry, packet: SiPacket) {
        match packet {
            SiPacket::Connect { ns, payload } => {
                self.establish(entry, ns, payload).await;
            }
            SiPacket::Event { name, args, .. } => {
                if !entry.ctx.is_connected() {
                    tracing::warn!(sid = %entry.ctx.sid, event = %name, "event before connect");
                    return;
                }
                self.handler.on_event(&entry.ctx, &name, args).await;
            }
            SiPacket::Disconnect { .. } => {
                entry.ctx.outbox.close();
                self.handler.on_disconnect(&entry.ctx).await;
            }
            // The client never needs to acknowledge anything we send.
            SiPacket::Ack { .. } | SiPacket::ConnectError { .. } => {}
        }
    }

    async fn handle_websocket(
        self: Arc<Self>,
        socket: WebSocket,
        version: Version,
        sid: Option<String>,
        query: HashMap<String, String>,
        remote: Option<SocketAddr>,
    ) {
        let (mut sink, mut stream) = socket.split();

        // Replies that must bypass the shared outbox (upgrade probe) go here.
        let (direct_tx, mut direct_rx) = mpsc::unbounded_channel::<Payload>();
        let sid_was_absent = sid.is_none();

        let entry = match sid {
            Some(sid) => match self.sessions.read().await.get(&sid).cloned() {
                Some(entry) => entry,
                None => {
                    let _ = sink.send(Message::Close(None)).await;
                    return;
                }
            },
            None => {
                // Direct websocket connection: no polling handshake happened, so
                // the open packet goes out over the websocket itself.
                let entry = self.create_session(version, query, remote).await;
                // Direct websocket: nothing to upgrade to.
                let open = EiPacket::Open(self.handshake(&entry.ctx.sid, version, false));
                if sink.send(to_ws_message(&open.encode())).await.is_err() {
                    return;
                }
                // Same as the polling handshake: v2 needs the namespace
                // established without being asked.
                if version == Version::V3 {
                    self.establish(&entry, socketio::DEFAULT_NS.to_string(), None)
                        .await;
                }
                entry
            }
        };

        let outbox = entry.ctx.outbox.clone();
        // Until the client sends the upgrade packet the websocket is only a
        // probe: the polling transport is still authoritative and owns the
        // outbox. Draining it here early would steal frames the client is still
        // waiting for over polling, which desynchronises the connection.
        let ws_active = Arc::new(AtomicBool::new(sid_was_absent));
        let activated = Arc::new(Notify::new());
        let ws_active_writer = ws_active.clone();
        let activated_writer = activated.clone();
        let writer = tokio::spawn(async move {
            loop {
                if !ws_active_writer.load(Ordering::SeqCst) {
                    // Probe phase. Deliberately does not touch the outbox:
                    // `wait_for_data` returns immediately when the queue is
                    // non-empty, so selecting on it while gated off would spin
                    // the CPU flat out and starve the runtime, because polling
                    // still owns those frames.
                    tokio::select! {
                        Some(frame) = direct_rx.recv() => {
                            if sink.send(to_ws_message(&frame)).await.is_err() {
                                return;
                            }
                        }
                        _ = activated_writer.notified() => {}
                        _ = tokio::time::sleep(Duration::from_millis(500)) => {}
                    }
                    continue;
                }
                tokio::select! {
                    Some(frame) = direct_rx.recv() => {
                        if sink.send(to_ws_message(&frame)).await.is_err() {
                            return;
                        }
                    }
                    _ = outbox.wait_for_data(Duration::from_millis(25)) => {
                        if outbox.is_closed() {
                            return;
                        }
                        for frame in outbox.drain() {
                            if sink.send(to_ws_message(&frame)).await.is_err() {
                                return;
                            }
                        }
                    }
                }
            }
        });

        let mut re = Reassembler::new();
        loop {
            let message = match stream.next().await {
                Some(Ok(message)) => message,
                // A read error must not be swallowed: the client keeps believing
                // it is connected while we have stopped reading, so every event
                // it sends afterwards vanishes silently.
                Some(Err(e)) => {
                    tracing::warn!(sid = %entry.ctx.sid, error = %e, "websocket read error");
                    break;
                }
                None => {
                    tracing::debug!(sid = %entry.ctx.sid, "websocket stream ended");
                    break;
                }
            };
            let frame = match message {
                Message::Text(t) => Payload::Text(t.to_string()),
                Message::Binary(b) => Payload::Binary(b.to_vec()),
                Message::Close(_) => break,
                // axum answers websocket-level pings itself.
                Message::Ping(_) | Message::Pong(_) => continue,
            };
            if let Err(e) = self
                .consume_frame(&entry, &mut re, frame, Some(&direct_tx))
                .await
            {
                tracing::warn!(sid = %entry.ctx.sid, error = %e, "websocket frame rejected");
            }
            // The upgrade packet flips the transport; from here on the
            // websocket writer may drain the shared outbox.
            if *entry.transport.lock().await == Transport::WebSocket
                && !ws_active.load(Ordering::SeqCst)
            {
                ws_active.store(true, Ordering::SeqCst);
                activated.notify_waiters();
            }
            if entry.ctx.outbox.is_closed() {
                break;
            }
        }

        entry.ctx.outbox.close();
        writer.abort();
        self.sessions.write().await.remove(&entry.ctx.sid);
        self.handler.on_disconnect(&entry.ctx).await;
    }
}

fn to_ws_message(frame: &Payload) -> Message {
    match frame {
        Payload::Text(t) => Message::Text(t.clone().into()),
        Payload::Binary(b) => Message::Binary(b.clone().into()),
    }
}

/// Keep debug logs readable when a template payload is megabytes long.
fn truncate(s: &str) -> String {
    const LIMIT: usize = 240;
    if s.len() <= LIMIT {
        s.to_string()
    } else {
        let mut end = LIMIT;
        while !s.is_char_boundary(end) {
            end -= 1;
        }
        format!("{}…(+{} bytes)", &s[..end], s.len() - end)
    }
}

fn connect_error_payload(err: &super::handler::AuthError) -> Value {
    let mut map = std::collections::BTreeMap::new();
    map.insert("message".to_string(), Value::String(err.message.clone()));
    if let Some(data) = &err.data {
        map.insert("data".to_string(), data.clone());
    }
    Value::Object(map)
}

/// Reflect the request origin back, matching the Electron client's CORS setup:
/// any page may connect, and the only real protection is the handshake token.
fn cors(status: StatusCode, body: String, origin: Option<&str>) -> Response {
    let mut response = Response::builder()
        .status(status)
        .header(axum::http::header::CONTENT_TYPE, "text/plain; charset=UTF-8");
    if let Some(origin) = origin {
        if let Ok(value) = HeaderValue::from_str(origin) {
            response = response
                .header(axum::http::header::ACCESS_CONTROL_ALLOW_ORIGIN, value)
                .header("Vary", "Origin");
        }
    }
    response
        .header(
            axum::http::header::ACCESS_CONTROL_ALLOW_METHODS,
            "GET, POST, PUT, DELETE, OPTIONS",
        )
        .header(axum::http::header::ACCESS_CONTROL_ALLOW_HEADERS, "*")
        .header(axum::http::header::ACCESS_CONTROL_ALLOW_CREDENTIALS, "false")
        .body(Body::from(body))
        .unwrap_or_else(|_| StatusCode::INTERNAL_SERVER_ERROR.into_response())
}

/// Minimal query-string parser.
///
/// Hand-rolled rather than pulling in `serde_urlencoded` because socket.io
/// clients send a couple of unusual keys and we want repeated or malformed
/// parameters to degrade rather than fail the whole request.
fn parse_query(raw: &str) -> HashMap<String, String> {
    let mut out = HashMap::new();
    for pair in raw.split('&') {
        if pair.is_empty() {
            continue;
        }
        let (key, value) = match pair.split_once('=') {
            Some((k, v)) => (k, v),
            None => (pair, ""),
        };
        out.insert(percent_decode(key), percent_decode(value));
    }
    out
}

fn percent_decode(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out: Vec<u8> = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'+' => {
                out.push(b' ');
                i += 1;
            }
            b'%' if i + 2 < bytes.len() => {
                let hi = (bytes[i + 1] as char).to_digit(16);
                let lo = (bytes[i + 2] as char).to_digit(16);
                match (hi, lo) {
                    (Some(h), Some(l)) => {
                        out.push((h * 16 + l) as u8);
                        i += 3;
                    }
                    _ => {
                        out.push(bytes[i]);
                        i += 1;
                    }
                }
            }
            other => {
                out.push(other);
                i += 1;
            }
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// Headers are only used to build the CORS response; kept for clarity at the
/// call sites that inspect them.
#[allow(dead_code)]
fn origin_of(headers: &HeaderMap) -> Option<String> {
    headers
        .get(axum::http::header::ORIGIN)
        .and_then(|v| v.to_str().ok())
        .map(|s| s.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_socket_io_query() {
        let q = parse_query("EIO=4&transport=polling&t=Oq3d2w1&sid=abc");
        assert_eq!(q.get("EIO").map(String::as_str), Some("4"));
        assert_eq!(q.get("transport").map(String::as_str), Some("polling"));
        assert_eq!(q.get("sid").map(String::as_str), Some("abc"));
    }

    #[test]
    fn percent_decodes_values() {
        assert_eq!(percent_decode("a%20b"), "a b");
        assert_eq!(percent_decode("a+b"), "a b");
        assert_eq!(percent_decode("%E4%B8%AD"), "中");
        assert_eq!(percent_decode("plain"), "plain");
        // Malformed escapes are passed through rather than dropped.
        assert_eq!(percent_decode("100%"), "100%");
    }

    #[test]
    fn handshake_omits_max_payload_for_v3() {
        let cfg = ServerConfig::default();
        let hs = Handshake {
            sid: "s".into(),
            upgrades: vec!["websocket".into()],
            ping_interval: 10_000,
            ping_timeout: 5_000,
            max_payload: Some(cfg.max_payload),
        };
        assert!(!hs.to_json(Version::V3).contains("maxPayload"));
        assert!(hs.to_json(Version::V4).contains("maxPayload"));
    }
}
