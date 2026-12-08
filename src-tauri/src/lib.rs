//! hiprint Tauri application.
//!
//! Wires together:
//! - the hiprint-core socket.io server + event dispatcher,
//! - the Windows platform implementation (printing / printer data),
//! - five webview windows running the pages migrated from Electron, each
//!   initialised with the config snapshot and the `require()` shim,
//! - the system tray, single-instance behaviour, and the `ipc_send` /
//!   `store_*` command surface the renderer shim calls.

mod commands;
mod inject;
mod plugins;
mod state;
mod tray;
mod ui;

use hiprint_core::net::{Dispatcher, LocalHandler, Server, ServerConfig, Side};
use std::path::PathBuf;
use std::sync::Arc;
use tauri::Manager;

#[cfg(windows)]
use hiprint_platform::WindowsPlatform;
#[cfg(windows)]
use hiprint_core::platform::PlatformError;
#[cfg(not(windows))]
use hiprint_core::platform::{HostInfo, NetworkAddresses, Platform, PlatformError};

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("info")),
        )
        .init();

    tauri::Builder::default()
        .plugin(tauri_plugin_single_instance::init(|app, _argv, _cwd| {
            if let Some(win) = app.get_webview_window("main") {
                let _ = win.unminimize();
                let _ = win.set_focus();
            }
        }))
        .plugin(tauri_plugin_autostart::init(
            tauri_plugin_autostart::MacosLauncher::LaunchAgent,
            None,
        ))
        .plugin(tauri_plugin_notification::init())
        .plugin(tauri_plugin_dialog::init())
        .plugin(tauri_plugin_opener::init())
        .plugin(tauri_plugin_deep_link::init())
        .invoke_handler(tauri::generate_handler![
            commands::ipc_send,
            commands::ipc_invoke,
            commands::store_set,
            commands::store_delete,
            commands::store_clear,
            commands::plugin_list,
            commands::plugin_download,
        ])
        .setup(|app| {
            let handle = app.handle().clone();

            // ---------------- config / state -------------------------------
            let app_data = handle.path().app_data_dir()?;
            let cfg_dir = app_data.join("jade-print");
            std::fs::create_dir_all(&cfg_dir)?;
            let config_path = cfg_dir.join("config.json");
            let (app_state, config) = state::AppState::load(config_path)?;
            let config = Arc::new(tokio::sync::RwLock::new(config));
            let script = inject::initialization_script(
                &app_state.snapshot(),
                "win32",
                env!("CARGO_PKG_VERSION"),
            );

            // ---------------- windows ---------------------------------------
            // Built here (not in tauri.conf.json) so every page receives the
            // initialization script; static config windows cannot.
            let make_window = |script: String,
                               label: &str,
                               title: &str,
                               url: &str,
                               w: f64,
                               h: f64,
                               visible: bool,
                               resizable: bool|
             -> Result<tauri::WebviewWindow, tauri::Error> {
                tauri::WebviewWindowBuilder::new(
                    &handle,
                    label,
                    tauri::WebviewUrl::App(url.into()),
                )
                .title(title)
                .inner_size(w, h)
                .visible(visible)
                .resizable(resizable)
                .initialization_script(&script)
                .build()
            };
            make_window(
                script.clone(),
                "main",
                "Jade Print",
                "index.html",
                500.0,
                300.0,
                true,
                false,
            )?;
            make_window(
                script.clone(),
                "set",
                "设置",
                "set.html",
                440.0,
                591.0,
                false,
                false,
            )?;
            make_window(
                script.clone(),
                "printlog",
                "打印记录",
                "printLog.html",
                1080.0,
                600.0,
                false,
                true,
            )?;
            make_window(
                script.clone(),
                "print",
                "打印",
                "print.html",
                100.0,
                100.0,
                false,
                false,
            )?;
            make_window(
                script.clone(),
                "render",
                "渲染",
                "render.html",
                300.0,
                500.0,
                false,
                true,
            )?;

            app.manage(app_state);
            tray::init(&handle)?;

            // ---------------- platform + dispatcher + server -----------------
            let platform = Arc::new(WindowsPlatform::new(
                env!("CARGO_PKG_VERSION"),
                cfg_dir.join("pdf"),
            ));
            let ui = Arc::new(ui::TauriUi::new(handle.clone()));
            let dispatcher = Arc::new(Dispatcher::new(
                config.clone(),
                Arc::new(hiprint_core::db::PrintLogStore::open(
                    &cfg_dir.join("database.sqlite"),
                )?),
                platform,
                ui,
                Side::Local,
                std::time::Duration::from_secs(120),
            ));
            let handler = LocalHandler::new(dispatcher);
            let server = Server::new(handler, ServerConfig::default());
            let router = server.router();

            let port = {
                let cfg = config.blocking_read();
                cfg.bindable_port().unwrap_or(17521)
            };
            tauri::async_runtime::spawn(async move {
                let listener = tokio::net::TcpListener::bind(("0.0.0.0", port))
                    .await
                    .expect("socket server bind");
                tracing::info!("socket.io server listening on {port}");
                if let Err(e) = axum::serve(
                    listener,
                    router.into_make_service_with_connect_info::<std::net::SocketAddr>(),
                )
                .await
                {
                    tracing::error!("socket server error: {e}");
                }
            });

            Ok(())
        })
        .run(tauri::generate_context!())
        .expect("error while running hiprint");
}

/// Non-Windows stand-in with the same constructor surface so the app crate
/// compiles on any host; every print call reports "not implemented".
#[cfg(not(windows))]
pub struct WindowsPlatform;

#[cfg(not(windows))]
impl WindowsPlatform {
    pub fn new(_version: impl Into<String>, _temp_dir: PathBuf) -> Self {
        WindowsPlatform
    }
}

#[cfg(not(windows))]
#[async_trait::async_trait]
impl Platform for WindowsPlatform {
    async fn host_info(&self) -> HostInfo {
        HostInfo {
            hostname: String::new(),
            machine_id: String::new(),
            version: String::new(),
            platform: "unknown".into(),
            arch: "unknown".into(),
        }
    }
    async fn network_addresses(&self) -> NetworkAddresses {
        NetworkAddresses::default()
    }
    async fn printers(&self) -> Vec<hiprint_core::print::PrinterInfo> {
        Vec::new()
    }
    async fn paper_size_info(
        &self,
        _printer: Option<&str>,
    ) -> Option<Vec<hiprint_core::print::PaperSizeInfo>> {
        None
    }
    async fn print(
        &self,
        _job: &hiprint_core::print::PrintJob,
    ) -> Result<hiprint_core::print::PrintOutcome, PlatformError> {
        Err(PlatformError::new("printing is only implemented on Windows"))
    }
    async fn render_jpeg(
        &self,
        _r: &hiprint_core::print::RenderRequest,
    ) -> Result<Vec<u8>, PlatformError> {
        Err(PlatformError::new("not implemented"))
    }
    async fn render_pdf(
        &self,
        _r: &hiprint_core::print::RenderRequest,
    ) -> Result<Vec<u8>, PlatformError> {
        Err(PlatformError::new("not implemented"))
    }
    async fn render_print(
        &self,
        _r: &hiprint_core::print::RenderRequest,
    ) -> Result<(), PlatformError> {
        Err(PlatformError::new("not implemented"))
    }
}
