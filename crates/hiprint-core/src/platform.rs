//! What the event layer needs from the platform layer.
//!
//! Everything that touches a webview, a print spooler, a network interface or
//! the registry lives behind these traits, so the protocol and event logic can
//! be exercised without any of it.

use crate::print::{PaperSizeInfo, PrintJob, PrintOutcome, PrinterInfo, RenderRequest};
use thiserror::Error;

/// A failure reported by the platform layer.
///
/// `kind` mirrors the `err.name` the Electron client forwarded (for example
/// `Error`), and `message` the `err.message`; both end up on the wire.
#[derive(Debug, Clone, PartialEq, Error)]
#[error("{message}")]
pub struct PlatformError {
    pub kind: String,
    pub message: String,
}

impl PlatformError {
    pub fn new(message: impl Into<String>) -> Self {
        PlatformError {
            kind: "Error".to_string(),
            message: message.into(),
        }
    }

    pub fn with_kind(kind: impl Into<String>, message: impl Into<String>) -> Self {
        PlatformError {
            kind: kind.into(),
            message: message.into(),
        }
    }
}

/// Host identity reported in `clientInfo`.
#[derive(Debug, Clone, PartialEq)]
pub struct HostInfo {
    pub hostname: String,
    /// Raw machine id, matching `node-machine-id`'s `original: true`. Changing
    /// the source would make transit services treat the install as a new device.
    pub machine_id: String,
    pub version: String,
    /// Node-style: `win32`, `darwin`, `linux`.
    pub platform: String,
    /// Node-style: `x64`, `ia32`, `arm64`.
    pub arch: String,
}

/// Addresses reported by the `address` event and in `clientInfo`.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct NetworkAddresses {
    pub ip: Option<String>,
    pub ipv6: Option<String>,
    pub mac: Option<String>,
}

/// Platform capabilities the event layer depends on.
#[async_trait::async_trait]
pub trait Platform: Send + Sync + 'static {
    async fn host_info(&self) -> HostInfo;

    async fn network_addresses(&self) -> NetworkAddresses;

    /// The printer list, in the wire shape.
    async fn printers(&self) -> Vec<PrinterInfo>;

    /// Paper sizes for one printer, or for every printer when `printer` is
    /// `None`. Windows only: returns `None` elsewhere, which is what makes
    /// `getPaperSizeInfo` silently not respond on other platforms.
    async fn paper_size_info(&self, _printer: Option<&str>) -> Option<Vec<PaperSizeInfo>> {
        None
    }

    /// Human-readable printer status, used in log lines and error messages.
    /// The Electron client delegated this to a helper executable; the text is
    /// part of what operators see in logs.
    async fn printer_status_message(&self, _printer: &str) -> String {
        "非Windows系统, 暂不支持".to_string()
    }

    /// Execute a print job. The implementation owns the renderer round trip
    /// (inject HTML, count pages, wait for images) and the spooling.
    async fn print(&self, job: &PrintJob) -> Result<PrintOutcome, PlatformError>;

    /// Render a template and return a JPEG of the whole print area.
    async fn render_jpeg(&self, request: &RenderRequest) -> Result<Vec<u8>, PlatformError>;

    /// Render a template and return a PDF.
    async fn render_pdf(&self, request: &RenderRequest) -> Result<Vec<u8>, PlatformError>;

    /// Render a template and print it directly.
    async fn render_print(&self, request: &RenderRequest) -> Result<(), PlatformError>;

    /// IPP over HTTP: message encoding and response parsing happen in the
    /// event layer; the platform only performs the POST.
    ///
    /// Returns the HTTP status together with the raw body so the caller can
    /// reproduce the original client's `IppResponseError` for non-200 replies.
    /// The URL keeps its original scheme (`ipp:` maps to plain HTTP; `ipps:`
    /// requires TLS on the platform side).
    async fn ipp_http_post(&self, _url: &str, _body: &[u8]) -> Result<(u16, Vec<u8>), PlatformError> {
        Err(PlatformError::new("IPP over HTTP 尚未实现"))
    }
}

/// Main-window feedback. The Electron client pushed these over IPC.
pub trait UiSink: Send + Sync + 'static {
    /// Number of connected plugin clients.
    fn server_connection(&self, count: usize);
    /// Whether the transit connection is up.
    fn client_connection(&self, connected: bool);
    /// Whether a print task is in flight.
    fn print_task(&self, busy: bool);
    /// Show a system notification.
    fn notify(&self, title: &str, body: &str);
}

/// A sink that discards everything, for tests and headless runs.
pub struct NoopUi;

impl UiSink for NoopUi {
    fn server_connection(&self, _count: usize) {}
    fn client_connection(&self, _connected: bool) {}
    fn print_task(&self, _busy: bool) {}
    fn notify(&self, _title: &str, _body: &str) {}
}

/// Node-style platform and architecture names.
///
/// `clientInfo.platform` / `clientInfo.arch` are read by plugin clients and
/// transit services, so they must keep JavaScript's spelling rather than
/// Rust's (`windows` / `macos`).
pub fn node_platform() -> &'static str {
    if cfg!(target_os = "windows") {
        "win32"
    } else if cfg!(target_os = "macos") {
        "darwin"
    } else if cfg!(target_os = "linux") {
        "linux"
    } else {
        "unknown"
    }
}

pub fn node_arch() -> &'static str {
    if cfg!(target_arch = "x86_64") {
        "x64"
    } else if cfg!(target_arch = "x86") {
        "ia32"
    } else if cfg!(target_arch = "aarch64") {
        "arm64"
    } else {
        "unknown"
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn platform_and_arch_use_javascript_spelling() {
        // Whichever host this runs on, the value must be one a plugin client
        // recognises — never Rust's `windows` / `macos` / `x86_64`.
        assert!(["win32", "darwin", "linux", "unknown"].contains(&node_platform()));
        assert!(["x64", "ia32", "arm64", "unknown"].contains(&node_arch()));
        assert!(!node_platform().contains("macos"));
        assert_ne!(node_arch(), "x86_64");
    }

    #[test]
    fn platform_error_formats_as_its_message() {
        let e = PlatformError::new("打印机离线");
        assert_eq!(e.to_string(), "打印机离线");
        assert_eq!(e.kind, "Error");

        let e = PlatformError::with_kind("TypeError", "bad arg");
        assert_eq!(e.kind, "TypeError");
        assert_eq!(e.message, "bad arg");
    }
}
