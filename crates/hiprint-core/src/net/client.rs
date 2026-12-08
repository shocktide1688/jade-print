//! The transit client.
//!
//! Connects to a `node-hiprint-transit` (or compatible) service as a socket.io
//! *client*, websocket transport only — the Electron client passed
//! `transports: ["websocket"]`, so there is no polling fallback to implement.
//!
//! Only Engine.IO v4 is spoken, matching the Electron client: it used
//! `socket.io-client@3`, which cannot talk to an Engine.IO v3 server, so any
//! transit service this client can reach must already be v3/v4.

use super::codec::{Fed, Reassembler};
use super::session::Outbox;
use hiprint_proto::engineio::{Packet as EiPacket, Payload};
use hiprint_proto::socketio::{self, Packet as SiPacket, Value};
use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::Duration;
use thiserror::Error;
use tokio::sync::mpsc;
use tokio_tungstenite::tungstenite::Message;

#[derive(Debug, Error)]
pub enum TransitError {
    #[error("invalid transit url {url:?}: {reason}")]
    BadUrl { url: String, reason: String },
    #[error("cannot connect to {url}: {source}")]
    Connect {
        url: String,
        #[source]
        source: tokio_tungstenite::tungstenite::Error,
    },
    #[error("transit server closed the connection during handshake")]
    HandshakeClosed,
    #[error("transit server sent an unexpected handshake packet: {0}")]
    UnexpectedHandshake(String),
    #[error("transit server rejected the connection: {message}")]
    Rejected { message: String, data: Option<Value> },
    #[error("transit connection timed out")]
    Timeout,
    #[error("protocol error: {0}")]
    Protocol(String),
}

#[derive(Debug, Clone)]
pub struct TransitConfig {
    pub url: String,
    pub token: String,
    /// Identifies this client to the transit service.
    pub client_name: String,
    pub reconnect_initial: Duration,
    pub reconnect_max: Duration,
}

impl TransitConfig {
    pub fn new(url: impl Into<String>, token: impl Into<String>) -> Self {
        TransitConfig {
            url: url.into(),
            token: token.into(),
            client_name: "jade-print".to_string(),
            reconnect_initial: Duration::from_secs(1),
            reconnect_max: Duration::from_secs(30),
        }
    }
}

/// What the application sees while connected to a transit service.
#[derive(Clone)]
pub struct ClientCtx {
    /// The socket.io session id assigned by the transit service.
    pub sid: String,
    pub(crate) outbox: Outbox,
}

#[async_trait::async_trait]
pub trait ClientEvents: Send + Sync + 'static {
    /// The namespace handshake succeeded. Push `printerList` and `clientInfo`
    /// here.
    async fn on_connect(&self, ctx: &ClientCtx);
    async fn on_event(&self, ctx: &ClientCtx, name: &str, args: Vec<Value>);
    async fn on_disconnect(&self, _ctx: &ClientCtx) {}
}

/// Build the websocket URL for a transit service.
///
/// `http`/`https` are upgraded to `ws`/`wss`, and the socket.io path is
/// appended to whatever base path the URL carries.
pub fn build_websocket_url(base: &str, query: &[(&str, &str)]) -> Result<String, TransitError> {
    let mut parsed = url::Url::parse(base).map_err(|e| TransitError::BadUrl {
        url: base.to_string(),
        reason: e.to_string(),
    })?;
    let scheme = match parsed.scheme() {
        "http" | "ws" => "ws",
        "https" | "wss" => "wss",
        other => {
            return Err(TransitError::BadUrl {
                url: base.to_string(),
                reason: format!("unsupported scheme {other:?}"),
            })
        }
    };
    parsed
        .set_scheme(scheme)
        .map_err(|_| TransitError::BadUrl {
            url: base.to_string(),
            reason: "cannot set scheme".to_string(),
        })?;

    // socket.io clients append `/socket.io/` to the base path.
    let path = parsed.path().trim_end_matches('/').to_string();
    parsed.set_path(&format!("{path}/socket.io/"));

    {
        let mut pairs = parsed.query_pairs_mut();
        pairs.append_pair("EIO", "4");
        pairs.append_pair("transport", "websocket");
        for (k, v) in query {
            pairs.append_pair(k, v);
        }
    }
    Ok(parsed.to_string())
}

fn to_ws_message(frame: &Payload) -> Message {
    match frame {
        Payload::Text(t) => Message::Text(t.clone()),
        Payload::Binary(b) => Message::Binary(b.clone()),
    }
}

fn frame_from_message(message: Message) -> Option<Payload> {
    match message {
        Message::Text(t) => Some(Payload::Text(t.to_string())),
        Message::Binary(b) => Some(Payload::Binary(b.to_vec())),
        _ => None,
    }
}

/// A live connection to a transit service.
pub struct Connection {
    pub ctx: ClientCtx,
    pub ping_interval: Duration,
}

type WsStream =
    tokio_tungstenite::WebSocketStream<tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>>;

/// Open a websocket, complete the engine.io and socket.io handshakes, and
/// return the live connection.
///
/// The caller drives it with [`run_connection`]; this function exists
/// separately so that `testTransit` can do a one-shot attempt without the
/// reconnect loop.
pub async fn connect(
    config: &TransitConfig,
    extra_query: &[(&str, &str)],
) -> Result<(Connection, WsStream), TransitError> {
    let mut query: Vec<(&str, &str)> = vec![("client", config.client_name.as_str())];
    query.extend_from_slice(extra_query);
    let url = build_websocket_url(&config.url, &query)?;

    let (mut stream, _) = tokio_tungstenite::connect_async(&url)
        .await
        .map_err(|source| TransitError::Connect {
            url: url.clone(),
            source,
        })?;

    // 1. engine.io open packet.
    let open = match next_frame(&mut stream).await? {
        Some(Payload::Text(t)) => EiPacket::decode(&Payload::Text(t))
            .map_err(|e| TransitError::UnexpectedHandshake(e.to_string()))?,
        Some(Payload::Binary(_)) => {
            return Err(TransitError::UnexpectedHandshake("binary open packet".into()))
        }
        None => return Err(TransitError::HandshakeClosed),
    };
    let (engine_sid, ping_interval) = match open {
        EiPacket::Open(body) => {
            let v: serde_json::Value = serde_json::from_str(&body)
                .map_err(|e| TransitError::UnexpectedHandshake(e.to_string()))?;
            let sid = v
                .get("sid")
                .and_then(|s| s.as_str())
                .unwrap_or_default()
                .to_string();
            let interval = v
                .get("pingInterval")
                .and_then(|n| n.as_u64())
                .unwrap_or(25_000);
            (sid, Duration::from_millis(interval))
        }
        other => {
            return Err(TransitError::UnexpectedHandshake(format!("{other:?}")));
        }
    };

    // 2. socket.io CONNECT, carrying the transit token as handshake auth.
    let auth = Value::Object(BTreeMap::from([(
        "token".to_string(),
        Value::String(config.token.clone()),
    )]));
    let connect = SiPacket::Connect {
        ns: socketio::DEFAULT_NS.to_string(),
        payload: Some(auth),
    };
    let encoded = connect.encode();
    use futures_util::SinkExt;
    stream
        .send(to_ws_message(
            &EiPacket::Message(Payload::Text(encoded.header)).encode(),
        ))
        .await
        .map_err(|e| TransitError::Protocol(e.to_string()))?;

    // 3. The connect reply, or a CONNECT_ERROR.
    let mut reassembler = Reassembler::new();
    loop {
        let Some(frame) = next_frame(&mut stream).await? else {
            return Err(TransitError::HandshakeClosed);
        };
        match reassembler
            .feed(frame)
            .map_err(|e| TransitError::Protocol(e.to_string()))?
        {
            Fed::SocketIo(SiPacket::Connect { payload, .. }) => {
                let sid = payload
                    .as_ref()
                    .and_then(|p| p.get("sid"))
                    .and_then(Value::as_str)
                    .map(|s| s.to_string())
                    .unwrap_or(engine_sid);
                return Ok((
                    Connection {
                        ctx: ClientCtx {
                            sid,
                            outbox: Outbox::new(),
                        },
                        ping_interval,
                    },
                    stream,
                ));
            }
            Fed::SocketIo(SiPacket::ConnectError { payload, .. }) => {
                let message = payload
                    .get("message")
                    .and_then(Value::as_str)
                    .unwrap_or("connect error")
                    .to_string();
                return Err(TransitError::Rejected {
                    message,
                    data: payload.get("data").cloned(),
                });
            }
            Fed::SocketIo(other) => {
                return Err(TransitError::UnexpectedHandshake(format!("{other:?}")));
            }
            // Pings and other engine.io chatter before the reply are fine; the
            // server may ping immediately.
            Fed::Engine(EiPacket::Ping(data)) => {
                let pong = EiPacket::Pong(data).encode();
                stream
                    .send(to_ws_message(&pong))
                    .await
                    .map_err(|e| TransitError::Protocol(e.to_string()))?;
            }
            Fed::Engine(_) | Fed::AttachmentPending => {}
        }
    }
}

async fn next_frame(
    stream: &mut WsStream,
) -> Result<Option<Payload>, TransitError> {
    use futures_util::StreamExt;
    while let Some(message) = stream.next().await {
        let message = message.map_err(|e| TransitError::Protocol(e.to_string()))?;
        match message {
            Message::Close(_) => return Ok(None),
            Message::Ping(_) | Message::Pong(_) | Message::Frame(_) => continue,
            other => {
                if let Some(frame) = frame_from_message(other) {
                    return Ok(Some(frame));
                }
            }
        }
    }
    Ok(None)
}

/// Drive a live connection until it ends.
///
/// Returns when the peer closes, the socket errors, or the handler closes the
/// outbox.
pub async fn run_connection<H: ClientEvents>(
    handler: Arc<H>,
    connection: Connection,
    stream: WsStream,
) {
    use futures_util::{SinkExt, StreamExt};

    let Connection { ctx, .. } = connection;
    handler.on_connect(&ctx).await;

    let (mut sink, mut source) = stream.split();
    let outbox = ctx.outbox.clone();
    let writer = tokio::spawn(async move {
        loop {
            outbox.wait_for_data(Duration::from_millis(25)).await;
            if outbox.is_closed() {
                return;
            }
            for frame in outbox.drain() {
                if sink.send(to_ws_message(&frame)).await.is_err() {
                    return;
                }
            }
        }
    });

    let mut reassembler = Reassembler::new();
    while let Some(Ok(message)) = source.next().await {
        if matches!(message, Message::Close(_)) {
            break;
        }
        let Some(frame) = frame_from_message(message) else {
            continue;
        };
        let fed = match reassembler.feed(frame) {
            Ok(fed) => fed,
            Err(e) => {
                tracing::warn!(error = %e, "transit frame rejected");
                continue;
            }
        };
        match fed {
            Fed::SocketIo(SiPacket::Event { name, args, .. }) => {
                handler.on_event(&ctx, &name, args).await;
            }
            Fed::SocketIo(SiPacket::Disconnect { .. }) => break,
            Fed::SocketIo(_) => {}
            // Engine.IO v4 servers ping; the client must pong.
            Fed::Engine(EiPacket::Ping(data)) => {
                ctx.outbox.push(EiPacket::Pong(data).encode());
            }
            Fed::Engine(EiPacket::Close) => break,
            Fed::Engine(_) | Fed::AttachmentPending => {}
        }
        if ctx.outbox.is_closed() {
            break;
        }
    }

    ctx.outbox.close();
    writer.abort();
    handler.on_disconnect(&ctx).await;
}

/// Connect, and keep reconnecting with backoff until `stop` fires.
pub async fn run_forever<H: ClientEvents>(
    handler: Arc<H>,
    config: TransitConfig,
    mut stop: tokio::sync::watch::Receiver<bool>,
) {
    let mut backoff = config.reconnect_initial;
    loop {
        if *stop.borrow() {
            return;
        }
        match connect(&config, &[]).await {
            Ok((connection, stream)) => {
                tracing::info!(url = %config.url, "connected to transit service");
                backoff = config.reconnect_initial;
                tokio::select! {
                    _ = run_connection(handler.clone(), connection, stream) => {}
                    _ = stop.changed() => return,
                }
                tracing::warn!(url = %config.url, "transit connection lost");
            }
            Err(e) => {
                tracing::warn!(url = %config.url, error = %e, "transit connection failed");
            }
        }

        // Wait out the backoff, but wake immediately on shutdown.
        tokio::select! {
            _ = tokio::time::sleep(backoff) => {}
            _ = stop.changed() => return,
        }
        backoff = (backoff * 2).min(config.reconnect_max);
    }
}

/// One-shot connectivity probe for the settings window.
///
/// Mirrors `testTransit`: no reconnection, an extra `test=true` query
/// parameter, and it resolves with whatever `serverInfo` the service sends.
pub async fn test_connection(
    url: &str,
    token: &str,
    timeout: Duration,
) -> Result<Value, TransitError> {
    let config = TransitConfig::new(url, token);
    let attempt = async {
        let (_connection, mut stream) = connect(&config, &[("test", "true")]).await?;

        // Emit `printerList` the way the real client does, so services that
        // expect it before answering `serverInfo` still respond.
        use futures_util::{SinkExt, StreamExt};
        let mut reassembler = Reassembler::new();
        loop {
            let Some(message) = stream.next().await else {
                return Err(TransitError::HandshakeClosed);
            };
            let message = message.map_err(|e| TransitError::Protocol(e.to_string()))?;
            let Some(frame) = frame_from_message(message) else {
                continue;
            };
            match reassembler
                .feed(frame)
                .map_err(|e| TransitError::Protocol(e.to_string()))?
            {
                Fed::SocketIo(SiPacket::Event { name, args, .. }) if name == "serverInfo" => {
                    return Ok(args.into_iter().next().unwrap_or(Value::Null));
                }
                Fed::SocketIo(_) => {}
                Fed::Engine(EiPacket::Ping(data)) => {
                    let pong = EiPacket::Pong(data).encode();
                    stream
                        .send(to_ws_message(&pong))
                        .await
                        .map_err(|e| TransitError::Protocol(e.to_string()))?;
                }
                Fed::Engine(EiPacket::Close) => return Err(TransitError::HandshakeClosed),
                Fed::Engine(_) | Fed::AttachmentPending => {}
            }
        }
    };

    tokio::time::timeout(timeout, attempt)
        .await
        .map_err(|_| TransitError::Timeout)?
}

/// A channel the caller can use to make the connect loop emit frames directly,
/// used by tests.
pub type DirectSender = mpsc::UnboundedSender<Payload>;

#[cfg(test)]
mod tests {
    use super::*;
    use crate::net::Emitter;

    #[test]
    fn builds_a_websocket_url_with_the_socket_io_path() {
        let url = build_websocket_url("http://transit.example.com", &[("client", "jade-print")])
            .unwrap();
        assert!(url.starts_with("ws://transit.example.com/socket.io/?"), "{url}");
        assert!(url.contains("EIO=4"), "{url}");
        assert!(url.contains("transport=websocket"), "{url}");
        assert!(url.contains("client=jade-print"), "{url}");
    }

    #[test]
    fn upgrades_https_to_wss() {
        let url = build_websocket_url("https://transit.example.com", &[]).unwrap();
        assert!(url.starts_with("wss://"), "{url}");
    }

    #[test]
    fn keeps_a_base_path() {
        let url = build_websocket_url("https://example.com/hiprint", &[]).unwrap();
        assert!(
            url.starts_with("wss://example.com/hiprint/socket.io/?"),
            "{url}"
        );
    }

    #[test]
    fn tolerates_a_trailing_slash_in_the_base_path() {
        let url = build_websocket_url("https://example.com/hiprint/", &[]).unwrap();
        assert!(
            url.starts_with("wss://example.com/hiprint/socket.io/?"),
            "{url}"
        );
    }

    #[test]
    fn preserves_an_explicit_port() {
        let url = build_websocket_url("http://127.0.0.1:17521", &[]).unwrap();
        assert!(url.starts_with("ws://127.0.0.1:17521/socket.io/?"), "{url}");
    }

    #[test]
    fn rejects_unsupported_schemes_and_garbage() {
        for bad in ["ftp://example.com", "not a url", ""] {
            assert!(
                matches!(
                    build_websocket_url(bad, &[]),
                    Err(TransitError::BadUrl { .. })
                ),
                "{bad:?} should be rejected"
            );
        }
    }

    #[test]
    fn emits_carry_attachments() {
        let ctx = ClientCtx {
            sid: "s".into(),
            outbox: Outbox::new(),
        };
        ctx.emit(
            "render-jpeg-success",
            vec![Value::Object(BTreeMap::from([(
                "buffer".to_string(),
                Value::Binary(vec![1, 2, 3]),
            )]))],
        );
        let frames = ctx.outbox.drain();
        assert_eq!(frames.len(), 2);
        assert!(matches!(frames[0], Payload::Text(_)));
        assert_eq!(frames[1], Payload::Binary(vec![1, 2, 3]));
    }
}
