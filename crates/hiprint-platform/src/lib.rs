//! Windows implementation of the hiprint `Platform` trait.
//!
//! Everything here was validated by the spikes in `spikes/` on the
//! verification machine: WebView2 PrintToPdf from a hidden window
//! (`wv2-pdf`), GDI spooling with DEVMODE control (`gdi-spool`), and printer /
//! machine / address enumeration (`wininfo`).
//!
//! On non-Windows targets this crate compiles to a stub so the workspace
//! still builds for tests; the Windows sources live behind `cfg(windows)`.

#[cfg(windows)]
pub mod win;

/// Status-bit wording shared by log lines and the `getPaperSizeInfo` payload.
pub mod status;

pub use status::status_message;

#[cfg(windows)]
pub use win::render::{render_html_to_pdf, RenderedPdf};
#[cfg(windows)]
pub use win::{addresses, machine_id, WindowsPlatform};

/// Non-Windows stubs keep the Tauri crate compilable on any host; the app is
/// Windows-first and never calls these there.
#[cfg(not(windows))]
pub fn machine_id() -> String {
    String::new()
}

#[cfg(not(windows))]
pub fn addresses() -> StubAddresses {
    StubAddresses::default()
}

/// Non-Windows placeholder for the network-address triple.
#[cfg(not(windows))]
#[derive(Debug, Clone, Default, PartialEq)]
pub struct StubAddresses {
    pub ip: Option<String>,
    pub ipv6: Option<String>,
    pub mac: Option<String>,
}
