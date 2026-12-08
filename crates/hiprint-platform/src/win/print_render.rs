//! Shared render→output pipeline used by both `Platform::print` and
//! `Platform::render_print`: produce a PDF from a render request, then
//! optionally spool it.

use super::render::render_html_to_pdf;
use super::spool::spool_pdf;
use hiprint_core::platform::PlatformError;
use hiprint_core::print::PrintParams;
use std::path::{Path, PathBuf};
use std::time::Duration;

/// Render an HTML string to a PDF file in `out_dir`.
pub fn render_to_pdf_file(
    html: &str,
    out_dir: &Path,
    job_id: &str,
    image_wait: Duration,
    timeout: Duration,
) -> Result<(PathBuf, u64), PlatformError> {
    let stamp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs();
    let stamp_hex = format!("{stamp:x}");

    let out_dir = out_dir.join("hiprint");
    std::fs::create_dir_all(&out_dir).map_err(|e| PlatformError::new(e.to_string()))?;
    let pdf_path = out_dir.join(format!("{stamp_hex}_{job_id}.pdf"));

    let profile = out_dir
        .parent()
        .unwrap_or(out_dir.as_path())
        .join("render-profile")
        .join(format!("{stamp_hex}_{job_id}"));
    std::fs::create_dir_all(&profile).map_err(|e| PlatformError::new(e.to_string()))?;

    let html_owned = html.to_string();
    let pdf_path_owned = pdf_path.clone();
    let profile_owned = profile.clone();
    let rendered = std::thread::Builder::new()
        .name("jade-print-render".into())
        .spawn(move || {
            render_html_to_pdf(
                &html_owned,
                &pdf_path_owned,
                &profile_owned,
                image_wait,
                timeout,
            )
        })
        .map_err(|e| PlatformError::new(format!("render spawn: {e}")))?
        .join()
        .map_err(|_| PlatformError::new("render thread panicked"))?
        .map_err(PlatformError::new)?;

    Ok((rendered.path, rendered.size))
}

/// Spool a PDF to a printer with Print-to-PDF port detection.
pub fn spool_to_printer(
    pdf: &Path,
    printer: &str,
    port: &str,
    params: &PrintParams,
    temp_dir: &Path,
    job_id: &str,
) -> Result<(), PlatformError> {
    let spool_output = if port.eq_ignore_ascii_case("PORTPROMPT:")
        || port.eq_ignore_ascii_case("FILE:")
    {
        let out = temp_dir.join("spooled").join(format!("{job_id}.pdf"));
        std::fs::create_dir_all(out.parent().unwrap_or(temp_dir))
            .map_err(|e| PlatformError::new(e.to_string()))?;
        Some(out)
    } else {
        None
    };
    spool_pdf(pdf, printer, params, spool_output.as_deref())
}

/// Build a minimal but valid HTML document wrapping raw body content.
pub fn wrap_html(body: &str, title: &str) -> String {
    format!(
        r#"<!DOCTYPE html>
<html><head><meta charset="utf-8"><title>{title}</title><style>
body {{ margin: 16px; font-family: "Microsoft YaHei", sans-serif; }}
</style></head><body>
{body}
</body></html>"#
    )
}
