//! Transit client used by `tests/conformance/transit.mjs`.
//!
//! Connects to a real socket.io server as a transit client and lets the test
//! drive it. Prints one line per event it emits so the Node side can assert on
//! them.
//!
//! Environment:
//!   HIPRINT_TRANSIT_URL      transit service base url
//!   HIPRINT_TOKEN            handshake auth token
//!   HIPRINT_TRANSIT_SECONDS  how long to stay connected (default 8)
//!   HIPRINT_TRANSIT_ONCE     if `1`, make a single connect attempt and report
//!                            the outcome instead of running the reconnect loop

use hiprint_core::config::Config;
use hiprint_core::db::PrintLogStore;
use hiprint_core::net::client::{connect, run_forever, ClientCtx, ClientEvents, TransitConfig};
use hiprint_core::net::{Dispatcher, Side, TransitHandler};
use hiprint_core::platform::{HostInfo, NetworkAddresses, Platform, PlatformError, UiSink};
use hiprint_core::print::{PrintJob, PrintOutcome, PrinterInfo, RenderRequest};
use hiprint_proto::socketio::Value;
use std::sync::Arc;
use std::time::Duration;

struct TestPlatform;

#[async_trait::async_trait]
impl Platform for TestPlatform {
    async fn host_info(&self) -> HostInfo {
        HostInfo {
            hostname: "transit-test-host".into(),
            machine_id: "transit-machine-id".into(),
            version: env!("CARGO_PKG_VERSION").into(),
            platform: "win32".into(),
            arch: "x64".into(),
        }
    }
    async fn network_addresses(&self) -> NetworkAddresses {
        NetworkAddresses {
            ip: Some("192.168.1.10".into()),
            ipv6: Some("fe80::1".into()),
            mac: Some("00:11:22:33:44:55".into()),
        }
    }
    async fn printers(&self) -> Vec<PrinterInfo> {
        vec![PrinterInfo {
            name: "XP-58".into(),
            display_name: "XP-58".into(),
            description: "热敏小票打印机".into(),
            is_default: true,
            status: 0,
            options: Default::default(),
            port: String::new(),
        }]
    }
    async fn print(&self, job: &PrintJob) -> Result<PrintOutcome, PlatformError> {
        Ok(PrintOutcome {
            device_name: job.device_name.clone(),
            page_num: job.page_num.or(Some(1)),
        })
    }
    async fn render_jpeg(&self, _r: &RenderRequest) -> Result<Vec<u8>, PlatformError> {
        Ok(vec![0xff, 0xd8, 0xff])
    }
    async fn render_pdf(&self, _r: &RenderRequest) -> Result<Vec<u8>, PlatformError> {
        Ok(b"%PDF-1.7".to_vec())
    }
    async fn render_print(&self, _r: &RenderRequest) -> Result<(), PlatformError> {
        Ok(())
    }
}

struct LoggingUi;

impl UiSink for LoggingUi {
    fn server_connection(&self, count: usize) {
        println!("UI serverConnection {count}");
    }
    fn client_connection(&self, connected: bool) {
        println!("UI clientConnection {connected}");
    }
    fn print_task(&self, busy: bool) {
        println!("UI printTask {busy}");
    }
    fn notify(&self, title: &str, body: &str) {
        println!("UI notify {title} | {body}");
    }
}

/// Wraps the real handler so every emitted event is echoed to stdout, which is
/// what the Node test asserts on.
struct TracingHandler {
    inner: TransitHandler<TestPlatform, LoggingUi>,
}

#[async_trait::async_trait]
impl ClientEvents for TracingHandler {
    async fn on_connect(&self, ctx: &ClientCtx) {
        println!("CONNECTED sid={}", ctx.sid);
        self.inner.on_connect(ctx).await;
    }
    async fn on_event(&self, ctx: &ClientCtx, name: &str, args: Vec<Value>) {
        println!("IN {name}");
        self.inner.on_event(ctx, name, args).await;
    }
    async fn on_disconnect(&self, ctx: &ClientCtx) {
        println!("DISCONNECTED");
        self.inner.on_disconnect(ctx).await;
    }
}

#[tokio::main]
async fn main() {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("info")),
        )
        .init();

    let url = std::env::var("HIPRINT_TRANSIT_URL").expect("HIPRINT_TRANSIT_URL is required");
    let token = std::env::var("HIPRINT_TOKEN").unwrap_or_default();
    let seconds: u64 = std::env::var("HIPRINT_TRANSIT_SECONDS")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(8);
    let once = std::env::var("HIPRINT_TRANSIT_ONCE").as_deref() == Ok("1");

    let dir = std::env::temp_dir().join(format!("hiprint-transit-{}", uuid::Uuid::now_v7()));
    std::fs::create_dir_all(&dir).expect("temp dir");
    let store = Arc::new(PrintLogStore::open(&dir.join("database.sqlite")).expect("open db"));
    let dispatcher = Arc::new(Dispatcher::new(
        Arc::new(tokio::sync::RwLock::new(Config::default())),
        store,
        Arc::new(TestPlatform),
        Arc::new(LoggingUi),
        Side::Transit,
        Duration::from_secs(10),
    ));
    let handler = Arc::new(TracingHandler {
        inner: TransitHandler::new(dispatcher, url.clone()),
    });
    let config = TransitConfig::new(url.clone(), token);

    if once {
        match connect(&config, &[]).await {
            Ok((connection, _stream)) => {
                println!("CONNECTED sid={}", connection.ctx.sid);
                std::process::exit(0);
            }
            Err(e) => {
                println!("CONNECT_FAILED {e}");
                std::process::exit(2);
            }
        }
    }

    let (stop_tx, stop_rx) = tokio::sync::watch::channel(false);
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_secs(seconds)).await;
        let _ = stop_tx.send(true);
    });

    run_forever(handler, config, stop_rx).await;
    println!("DONE");
}
