//! The `Platform` trait implementation for Windows: full print pipeline.

use super::print_render::{render_to_pdf_file, spool_to_printer, wrap_html};
use super::spool::spool_pdf;
use super::{addresses, machine_id, printers};
use crate::status::status_fields;
use hiprint_core::platform::{HostInfo, NetworkAddresses, Platform, PlatformError};
use hiprint_core::print::{
    JobKind, PaperSizeInfo, PrintJob, PrintOutcome, PrinterInfo, RenderRequest,
};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

/// Node-style host identity (the wire contract spells these JS-style).
pub fn host_info(version: &str) -> HostInfo {
    HostInfo {
        hostname: std::env::var("COMPUTERNAME").unwrap_or_default(),
        machine_id: machine_id(),
        version: version.to_string(),
        platform: "win32".into(),
        arch: if cfg!(target_arch = "x86_64") {
            "x64".into()
        } else if cfg!(target_arch = "aarch64") {
            "arm64".into()
        } else {
            "unknown".into()
        },
    }
}

/// Renders a job to a PDF file. Reserved for the future Tauri-webview
/// integration; the standalone renderer covers the current print path.
pub type RenderFn = Arc<
    dyn Fn(&PrintJob) -> Result<PathBuf, PlatformError> + Send + Sync,
>;

pub struct WindowsPlatform {
    pub version: String,
    pub temp_dir: PathBuf,
    /// How long to wait for page images after NavigationCompleted.
    pub image_wait: Duration,
}

impl WindowsPlatform {
    pub fn new(version: impl Into<String>, temp_dir: PathBuf) -> Self {
        WindowsPlatform {
            version: version.into(),
            temp_dir,
            image_wait: Duration::from_millis(1500),
        }
    }
}

#[async_trait::async_trait]
impl Platform for WindowsPlatform {
    async fn host_info(&self) -> HostInfo {
        host_info(&self.version)
    }

    async fn network_addresses(&self) -> NetworkAddresses {
        let a = addresses();
        NetworkAddresses {
            ip: a.ip,
            ipv6: a.ipv6,
            mac: a.mac,
        }
    }

    async fn printers(&self) -> Vec<PrinterInfo> {
        printers::list_printers().unwrap_or_default()
    }

    async fn paper_size_info(&self, printer: Option<&str>) -> Option<Vec<PaperSizeInfo>> {
        let printers = printers::list_printers().ok()?;
        let selected: Vec<&PrinterInfo> = match printer {
            Some(name) => printers.iter().filter(|p| p.name == name).collect(),
            None => printers.iter().collect(),
        };
        let mut out = Vec::with_capacity(selected.len());
        for p in selected {
            const DC_PAPERS: u16 = 16;
            const DC_PAPERSIZE: u16 = 18;
            const DC_PAPERNAMES: u16 = 17;
            let sizes = printers::paper_sizes(&p.name, &p.port, DC_PAPERS, DC_PAPERSIZE, DC_PAPERNAMES).unwrap_or_default();
            let (status, status_msg) = status_fields(p.status);
            out.push(PaperSizeInfo {
                printer_name: p.name.clone(),
                task_number: 0,
                status,
                status_msg,
                paper_sizes: sizes
                    .into_iter()
                    .map(|raw| hiprint_core::print::PaperSize {
                        height: raw.height as i64,
                        kind: raw.raw_kind,
                        paper_name: raw.paper_name,
                        raw_kind: raw.raw_kind,
                        width: raw.width as i64,
                    })
                    .collect(),
            });
        }
        Some(out)
    }

    async fn printer_status_message(&self, printer: &str) -> String {
        printers::printer_status_message(printer)
    }

    async fn print(&self, job: &PrintJob) -> Result<PrintOutcome, PlatformError> {
        // 1. Produce the PDF.
        let stamp = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_secs();
        let stamp_hex = format!("{stamp:x}");

        let pdf = match job.kind {
            JobKind::Html => {
                let html = job.html.clone().unwrap_or_default();
                let (path, _size) =
                    render_to_pdf_file(&html, &self.temp_dir, &job.task_id, self.image_wait, Duration::from_secs(90))?;
                path
            }
            JobKind::Pdf => PathBuf::from(job.pdf_path.clone().unwrap_or_default()),
            JobKind::UrlPdf => {
                let target = self.temp_dir.join("url_pdf").join(format!(
                    "{stamp_hex}_{}.pdf",
                    job.task_id
                ));
                if let Some(parent) = target.parent() {
                    std::fs::create_dir_all(parent)
                        .map_err(|e| PlatformError::new(e.to_string()))?;
                }
                let bytes = download(&job.pdf_path.clone().unwrap_or_default())
                    .await
                    .map_err(PlatformError::new)?;
                std::fs::write(&target, bytes)
                    .map_err(|e| PlatformError::new(e.to_string()))?;
                target
            }
            JobKind::BlobPdf => {
                let target = self.temp_dir.join("blob_pdf").join(format!(
                    "{stamp_hex}_{}.pdf",
                    job.task_id
                ));
                if let Some(parent) = target.parent() {
                    std::fs::create_dir_all(parent)
                        .map_err(|e| PlatformError::new(e.to_string()))?;
                }
                let bytes = job
                    .pdf_blob
                    .clone()
                    .ok_or_else(|| PlatformError::new("blob_pdf类型打印缺少pdf_blob参数"))?;
                std::fs::write(&target, bytes)
                    .map_err(|e| PlatformError::new(e.to_string()))?;
                target
            }
        };

        // 2. Spool. Print-to-PDF style ports need an explicit output file or
        //    the driver pops a save dialog — detect via the printer's port.
        let port = printers::printer_port(&job.device_name);
        let spool_output = if port.eq_ignore_ascii_case("PORTPROMPT:")
            || port.eq_ignore_ascii_case("FILE:")
        {
            let out = self.temp_dir.join("spooled").join(format!(
                "{stamp_hex}_{}.pdf",
                job.task_id
            ));
            if let Some(parent) = out.parent() {
                std::fs::create_dir_all(parent)
                    .map_err(|e| PlatformError::new(e.to_string()))?;
            }
            Some(out)
        } else {
            None
        };

        let outcome = super::spool::spool_pdf(&pdf, &job.device_name, &job.params, spool_output.as_deref())?;
        Ok(PrintOutcome {
            device_name: job.device_name.clone(),
            page_num: job.page_num.or(Some(1)),
        })
        .map(|o| {
            let _ = outcome;
            o
        })
    }

    async fn render_jpeg(&self, _request: &RenderRequest) -> Result<Vec<u8>, PlatformError> {
        Err(PlatformError::new(
            "render-jpeg 需要光栅化基础设施（PDFium），后续接入"
        ))
    }

    async fn render_pdf(&self, request: &RenderRequest) -> Result<Vec<u8>, PlatformError> {
        let html = request
            .html
            .clone()
            .or_else(|| request.data.as_ref().and_then(|d| d.as_str().map(|s| wrap_html(s, "jade-print"))));
        let html = html.ok_or_else(|| PlatformError::new("render-pdf 缺少 html 或 data"))?;
        let (pdf_path, _) = render_to_pdf_file(
            &html, &self.temp_dir, &request.task_id, self.image_wait, Duration::from_secs(90),
        )?;
        std::fs::read(&pdf_path).map_err(|e| PlatformError::new(e.to_string()))
    }

    async fn render_print(&self, request: &RenderRequest) -> Result<(), PlatformError> {
        let html = request
            .html
            .clone()
            .or_else(|| request.data.as_ref().and_then(|d| d.as_str().map(|s| wrap_html(s, "jade-print"))));
        let html = html.ok_or_else(|| PlatformError::new("render-print 缺少 html 或 data"))?;
        let (pdf, _) = render_to_pdf_file(
            &html, &self.temp_dir, &request.task_id, self.image_wait, Duration::from_secs(90),
        )?;
        let device = request.device_name.clone().unwrap_or_default();
        let port = printers::printer_port(&device);
        spool_to_printer(&pdf, &device, &port, &request.params, &self.temp_dir, &request.task_id)
    }
}

async fn download(url: &str) -> Result<Vec<u8>, String> {
    if !url.starts_with("http://") && !url.starts_with("https://") {
        return Err(format!("不支持的 pdf_path 协议: {url}"));
    }
    Err("url_pdf 下载由 Tauri 层提供".into())
}
