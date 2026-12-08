//! Conformance server used by `tests/conformance`.
//!
//! Implements just enough of the hiprint event surface to exercise the wire
//! protocol against real `socket.io-client` 2.x / 3.x / 4.x builds:
//! handshake, both transports, token auth, CJK payloads, binary attachments,
//! large payloads, and the `success` + `successs` double emit.
//!
//! Run with: `cargo run --example conformance_server`
//! Environment: `HIPRINT_PORT` (default 17521), `HIPRINT_TOKEN` (default empty
//! = no authentication).

use hiprint_core::net::{AuthError, Emitter, EventHandler, Server, ServerConfig, SessionCtx};
use hiprint_proto::socketio::Value;
use std::collections::BTreeMap;

fn obj(pairs: Vec<(&str, Value)>) -> Value {
    Value::Object(
        pairs
            .into_iter()
            .map(|(k, v)| (k.to_string(), v))
            .collect::<BTreeMap<_, _>>(),
    )
}

fn text(s: &str) -> Value {
    Value::String(s.to_string())
}

struct ConformanceHandler {
    token: String,
}

impl ConformanceHandler {
    fn printer_list() -> Value {
        Value::Array(vec![obj(vec![
            ("name", text("XP-58")),
            ("displayName", text("XP-58")),
            ("description", text("热敏小票打印机")),
            ("isDefault", Value::Bool(true)),
            ("status", Value::from(0u64)),
            (
                "options",
                obj(vec![
                    ("printer-location", text("前台")),
                    ("printer-make-and-model", text("Xprinter XP-58")),
                    ("system_driverinfo", text("XP-58")),
                ]),
            ),
        ])])
    }

    fn client_info() -> Value {
        obj(vec![
            ("hostname", text("conformance-host")),
            ("version", text(env!("CARGO_PKG_VERSION"))),
            // Node-style platform/arch are part of the wire contract.
            ("platform", text("win32")),
            ("arch", text("x64")),
            ("mac", text("00:11:22:33:44:55")),
            ("ip", text("192.168.1.10")),
            ("ipv6", text("::1")),
            ("clientUrl", text("http://192.168.1.10:17521")),
            ("machineId", text("conformance-machine-id")),
            ("nickName", text("")),
        ])
    }

    fn paper_size_info() -> Value {
        obj(vec![
            ("PrinterName", text("XP-58")),
            ("TaskNumber", Value::from(0u64)),
            ("Status", Value::from(0u64)),
            ("StatusMsg", text("准备就绪（Ready）")),
            (
                "PaperSizes",
                Value::Array(vec![obj(vec![
                    ("Height", Value::from(1100u64)),
                    ("Kind", Value::from(1u64)),
                    ("PaperName", text("信纸")),
                    ("RawKind", Value::from(1u64)),
                    ("Width", Value::from(850u64)),
                ])]),
            ),
        ])
    }
}

#[async_trait::async_trait]
impl EventHandler for ConformanceHandler {
    async fn authorize(&self, _ctx: &SessionCtx, auth: Option<&Value>) -> Result<(), AuthError> {
        if self.token.is_empty() {
            return Ok(());
        }
        let provided = auth.and_then(|a| a.get("token")).and_then(Value::as_str);
        if provided == Some(self.token.as_str()) {
            Ok(())
        } else {
            Err(AuthError::token_mismatch())
        }
    }

    async fn on_connect(&self, ctx: &SessionCtx) {
        // Order matters: the Electron client pushes printerList then clientInfo.
        ctx.emit("printerList", vec![Self::printer_list()]);
        ctx.emit("clientInfo", vec![Self::client_info()]);
    }

    async fn on_event(&self, ctx: &SessionCtx, name: &str, args: Vec<Value>) {
        match name {
            "echo" => ctx.emit("echo", args),
            "binaryEcho" => ctx.emit("binaryEcho", args),
            "bigPayload" => ctx.emit("bigPayload", args),
            "getClientInfo" => ctx.emit("clientInfo", vec![Self::client_info()]),
            "refreshPrinterList" => ctx.emit("printerList", vec![Self::printer_list()]),
            "getPaperSizeInfo" => ctx.emit("paperSizeInfo", vec![Self::paper_size_info()]),
            // Mirrors the real print path, which emits both names so that
            // vue-plugin-hiprint < 0.0.56 (listening on `successs`) still works.
            "news" => {
                let template_id = args
                    .first()
                    .and_then(|a| a.get("templateId"))
                    .cloned()
                    .unwrap_or(Value::Null);
                let reply_id = args
                    .first()
                    .and_then(|a| a.get("replyId"))
                    .cloned()
                    .unwrap_or(Value::Null);
                let result = obj(vec![
                    ("msg", text("打印成功")),
                    ("templateId", template_id),
                    ("replyId", reply_id),
                ]);
                ctx.emit("successs", vec![result.clone()]);
                ctx.emit("success", vec![result]);
            }
            other => ctx.emit("unknownEvent", vec![text(other)]),
        }
    }

    async fn on_disconnect(&self, _ctx: &SessionCtx) {}
}

#[tokio::main]
async fn main() {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("info")),
        )
        .init();

    let port: u16 = std::env::var("HIPRINT_PORT")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(17521);
    let token = std::env::var("HIPRINT_TOKEN").unwrap_or_default();

    let server = Server::new(
        ConformanceHandler {
            token: token.clone(),
        },
        ServerConfig::default(),
    );
    let app = server.router();

    let listener = tokio::net::TcpListener::bind(("127.0.0.1", port))
        .await
        .expect("failed to bind");
    println!("READY http://127.0.0.1:{port} token={}", if token.is_empty() { "none" } else { "set" });

    axum::serve(
        listener,
        app.into_make_service_with_connect_info::<std::net::SocketAddr>(),
    )
    .await
    .expect("server error");
}
