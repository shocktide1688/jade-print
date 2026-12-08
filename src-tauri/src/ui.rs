//! Tauri UI sink: pushes connection/busy state to the main window and fires
//! system notifications, mirroring the Electron client's IPC pushes.

use hiprint_core::platform::UiSink;
use tauri::{AppHandle, Emitter};
use tauri_plugin_notification::NotificationExt;

pub struct TauriUi {
    handle: AppHandle,
}

impl TauriUi {
    pub fn new(handle: AppHandle) -> Self {
        TauriUi { handle }
    }
}

impl UiSink for TauriUi {
    fn server_connection(&self, count: usize) {
        let _ = self.handle.emit("serverConnection", [count]);
    }
    fn client_connection(&self, connected: bool) {
        let _ = self.handle.emit("clientConnection", [connected]);
    }
    fn print_task(&self, busy: bool) {
        let _ = self.handle.emit("printTask", [busy]);
    }
    fn notify(&self, title: &str, body: &str) {
        let _ = self
            .handle
            .notification()
            .builder()
            .title(title)
            .body(body)
            .show();
    }
}
