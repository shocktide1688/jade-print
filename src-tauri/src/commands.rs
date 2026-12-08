//! The `ipc_send` / `ipc_invoke` / `store_*` commands the renderer shim calls.

use crate::state::AppState;
use serde_json::Value;
use tauri::{AppHandle, Emitter, Manager, State};
#[allow(unused_imports)]
use tauri_plugin_notification::NotificationExt;

/// ipcRenderer.send(channel, ...args): fire-and-forget with main-process
/// side effects. Channels mirror the Electron client's ipcMain handlers.
#[tauri::command]
pub async fn ipc_send(
    app: AppHandle,
    state: State<'_, AppState>,
    channel: String,
    args: Vec<Value>,
) -> Result<Value, String> {
    match channel.as_str() {
        "getMachineId" => {
            let id = hiprint_platform::machine_id();
            let _ = app.emit("machineId", [Value::String(id)]);
            Ok(Value::Null)
        }
        "getAddress" => {
            let addrs = hiprint_platform::addresses();
            let port = read_port(&state);
            let payload = serde_json::json!({
                "ip": addrs.ip.clone().unwrap_or_default(),
                "ipv6": addrs.ipv6.clone().unwrap_or_default(),
                "mac": addrs.mac.clone().unwrap_or_default(),
                "port": port,
            });
            let _ = app.emit("address", [payload]);
            Ok(Value::Null)
        }
        "openSetting" => {
            if let Some(win) = app.get_webview_window("set") {
                let _ = win.show();
                let _ = win.set_focus();
            }
            Ok(Value::Null)
        }
        "notification" => {
            let log_dir = state
                .config_path
                .parent()
                .map(|p| p.join("logs"))
                .unwrap_or_default();
            write_daily_log(&log_dir, "info", &format!(
                "{} {}",
                args.first().and_then(|v| v.get("title")).and_then(Value::as_str).unwrap_or(""),
                args.first().and_then(|v| v.get("body")).and_then(Value::as_str).unwrap_or(""),
            ));
            let title = args
                .first()
                .and_then(|v| v.get("title"))
                .and_then(Value::as_str)
                .unwrap_or("jade-print");
            let body = args
                .first()
                .and_then(|v| v.get("body"))
                .and_then(Value::as_str)
                .unwrap_or("");
            let _ = app
                .notification()
                .builder()
                .title(title)
                .body(body)
                .show();
            Ok(Value::Null)
        }
        "setConfig" => {
            // The Electron client showed a confirm dialog then relaunch.
            // Here we save and emit a config-changed event; the page decides
            // whether to reload.
            if let Some(config_obj) = args.first() {
                let config: hiprint_core::config::Config =
                    serde_json::from_value(config_obj.clone())
                        .map_err(|e| format!("invalid config: {e}"))?;
                config.save(&state.config_path).map_err(|e| e.to_string())?;
                state.update_from(&config);
                let _ = app.emit("configChanged", [config_obj.clone()]);
            }
            Ok(Value::Null)
        }
        "openPrintLog" => {
            if let Some(win) = app.get_webview_window("printlog") {
                let _ = win.show();
                let _ = win.set_focus();
            }
            Ok(Value::Null)
        }
        "reloadMainWindow" => {
            if let Some(win) = app.get_webview_window("main") {
                let _ = win.eval("window.location.reload()");
            }
            Ok(Value::Null)
        }
        other => {
            tracing::debug!(channel = %other, "ipc_send channel without handler yet");
            Ok(Value::Null)
        }
    }
}

/// Write a daily log line (mirrors electron-log's YYYY-MM-DD.log pattern).
pub fn write_daily_log(log_dir: &std::path::Path, level: &str, msg: &str) {
    let date = chrono::Utc::now().format("%Y-%m-%d");
    let file = log_dir.join(format!("{date}.log"));
    let now = chrono::Utc::now().format("%H:%M:%S");
    if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(file) {
        use std::io::Write;
        let _ = writeln!(f, "[{now}] [{level}] {msg}");
    }
}

/// ipcRenderer.invoke(channel, ...args): request/response form.
#[tauri::command]
pub async fn ipc_invoke(
    state: State<'_, AppState>,
    channel: String,
    _args: Vec<Value>,
) -> Result<Value, String> {
    match channel.as_str() {
        "config_snapshot" => Ok(serde_json::from_str(&state.snapshot())
            .unwrap_or(Value::Object(Default::default()))),
        _ => Err(format!("ipc_invoke channel not implemented: {channel}")),
    }
}

fn read_port(state: &State<'_, AppState>) -> u32 {
    state
        .snapshot_json_port()
        .unwrap_or(17521)
}

impl AppState {
    pub fn snapshot_json_port(&self) -> Option<u32> {
        let v: Value = serde_json::from_str(&self.snapshot()).ok()?;
        v.get("port").and_then(Value::as_u64).map(|p| p as u32)
    }
}

/// store.set(...): merge values into the config file and the snapshot.
#[tauri::command]
pub async fn store_set(
    app: AppHandle,
    state: State<'_, AppState>,
    values: Value,
) -> Result<Value, String> {
    let obj = values
        .as_object()
        .ok_or_else(|| "store_set expects an object".to_string())?
        .clone();
    let mut current: Value =
        serde_json::from_str(&state.snapshot()).unwrap_or(Value::Object(Default::default()));
    {
        let map = current
            .as_object_mut()
            .ok_or_else(|| "config snapshot is not an object".to_string())?;
        for (k, v) in &obj {
            map.insert(k.clone(), v.clone());
        }
    }
    let config: hiprint_core::config::Config =
        serde_json::from_value(current.clone()).map_err(|e| e.to_string())?;
    config.save(&state.config_path).map_err(|e| e.to_string())?;
    state.update_from(&config);
    let _ = app.emit("configChanged", [current.clone()]);
    Ok(Value::Null)
}

#[tauri::command]
pub async fn store_delete(
    state: State<'_, AppState>,
    key: String,
) -> Result<Value, String> {
    let mut current: Value =
        serde_json::from_str(&state.snapshot()).unwrap_or(Value::Object(Default::default()));
    if let Some(map) = current.as_object_mut() {
        map.remove(&key);
    }
    let config: hiprint_core::config::Config =
        serde_json::from_value(current).map_err(|e| e.to_string())?;
    config.save(&state.config_path).map_err(|e| e.to_string())?;
    state.update_from(&config);
    Ok(Value::Null)
}

#[tauri::command]
pub async fn store_clear(state: State<'_, AppState>) -> Result<Value, String> {
    let config = hiprint_core::config::Config::default();
    config.save(&state.config_path).map_err(|e| e.to_string())?;
    state.update_from(&config);
    Ok(Value::Null)
}


/// List plugin versions available in the writable plugins dir.
#[tauri::command]
pub async fn plugin_list(state: State<'_, AppState>) -> Result<Value, String> {
    let dir = plugin_dir(&state);
    let versions = crate::plugins::list_versions(&dir);
    serde_json::to_value(versions).map_err(|e| e.to_string())
}

/// Download a plugin version from npmmirror with HTTP status validation.
#[tauri::command]
pub async fn plugin_download(
    state: State<'_, AppState>,
    version: String,
) -> Result<Value, String> {
    crate::plugins::validate_version(&version)?;
    let dir = plugin_dir(&state);
    std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;

    for file in ["vue-plugin-hiprint.js", "print-lock.css"] {
        let url = crate::plugins::download_url(&version, file);
        let dst = dir.join(format!("{version}_{file}"));
        // Small file (<2MB), a blocking read over the async runtime is fine.
        let bytes = download_url_bytes(&url).await?;
        if bytes.is_empty() {
            return Err(format!("{file} 下载为空"));
        }
        std::fs::write(&dst, &bytes).map_err(|e| e.to_string())?;
    }

    let versions = crate::plugins::list_versions(&dir);
    serde_json::to_value(versions).map_err(|e| e.to_string())
}

fn plugin_dir(state: &State<'_, AppState>) -> std::path::PathBuf {
    state
        .config_path
        .parent()
        .map(|p| p.join("plugins"))
        .unwrap_or_else(|| std::path::PathBuf::from("plugins"))
}

/// Minimal HTTPS GET with status check (validates body is not an error page).
async fn download_url_bytes(url: &str) -> Result<Vec<u8>, String> {
    // Simple approach: use tauri_plugin_opener's underlying HTTP or a raw
    // TCP + TLS. For now, use std::net for HTTP (npmmirror redirects to
    // CDN which is HTTPS — so we need a real client). Delegating to the
    // PowerShell Invoke-WebRequest for now until reqwest lands.
    let output = tokio::process::Command::new("powershell")
        .args([
            "-NoProfile", "-Command",
            &format!(
                "[Net.ServicePointManager]::SecurityProtocol = [Net.SecurityProtocolType]::Tls12; \
                (Invoke-WebRequest -UseBasicParsing -Uri '{}' -MaximumRedirection 5).Content",
                url
            ),
        ])
        .output()
        .await
        .map_err(|e| format!("spawn powershell: {e}"))?;
    if !output.status.success() {
        return Err(format!("download failed: {}", String::from_utf8_lossy(&output.stderr)));
    }
    let status_check = String::from_utf8_lossy(&output.stdout);
    if status_check.contains("404") || status_check.contains("Not Found") {
        return Err("404 Not Found".into());
    }
    Ok(output.stdout)
}
