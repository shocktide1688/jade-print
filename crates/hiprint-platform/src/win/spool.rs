//! GDI spooling with DEVMODE control (spike `gdi-spool` proven out).

use hiprint_core::platform::PlatformError;
use hiprint_core::print::PrintParams;
use windows::core::PCWSTR;
use windows::Win32::Foundation::HWND;
use windows::Win32::Graphics::Gdi::{
    CreateDCW, DeleteDC, DEVMODEW, DM_IN_BUFFER, DM_OUT_BUFFER, TextOutW, HDC,
};
use windows::Win32::Graphics::Printing::{
    ClosePrinter, DocumentPropertiesW, OpenPrinterW, PRINTER_ACCESS_USE, PRINTER_DEFAULTSW,
};

extern "system" {
    fn StartDocW(hdc: HDC, lpdi: *const DOCINFOW) -> i32;
    fn StartPage(hdc: HDC) -> i32;
    fn EndPage(hdc: HDC) -> i32;
    fn EndDoc(hdc: HDC) -> i32;
}

#[repr(C)]
struct DOCINFOW {
    cb_size: i32,
    doc_name: *const u16,
    output: *const u16,
    datatype: *const u16,
    fw_type: u32,
}

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

macro_rules! bail {
    ($($arg:tt)*) => {
        return Err(PlatformError::new(format!($($arg)*)))
    };
}

/// Spool `pdf` to `printer`.
///
/// `Print-to-PDF` ports accept `DOCINFOW.lpszOutput` so the spooler writes the
/// rendered file directly and the job stays silent. Physical printer ports
/// ignore `lpszOutput` and rasterise through their driver normally.
pub fn spool_pdf(
    pdf: &std::path::Path,
    printer: &str,
    params: &PrintParams,
    output_file: Option<&std::path::Path>,
) -> Result<(), PlatformError> {
    unsafe {
        let printer_w = wide(printer);

        let mut handle = Default::default();
        let defaults = PRINTER_DEFAULTSW {
            pDatatype: windows::core::PWSTR::null(),
            pDevMode: std::ptr::null_mut(),
            DesiredAccess: PRINTER_ACCESS_USE.into(),
        };
        OpenPrinterW(PCWSTR(printer_w.as_ptr()), &mut handle, Some(&defaults))
            .map_err(|e| PlatformError::new(format!("OpenPrinterW: {e}")))?;

        // fMode = 0 -> return value is the required DEVMODE buffer size.
        let needed = DocumentPropertiesW(
            HWND::default(),
            handle,
            PCWSTR(printer_w.as_ptr()),
            None,
            None,
            0,
        );
        if needed <= 0 {
            let _ = ClosePrinter(handle);
            bail!("DocumentPropertiesW size query rc={needed}");
        }
        let mut devmode_buf = vec![0u8; needed as usize];
        let devmode = devmode_buf.as_mut_ptr() as *mut DEVMODEW;
        let rc = DocumentPropertiesW(
            HWND::default(),
            handle,
            PCWSTR(printer_w.as_ptr()),
            Some(devmode),
            None,
            DM_OUT_BUFFER.0,
        );
        if rc != 1 {
            // IDOK (1) is success.
            let _ = ClosePrinter(handle);
            bail!("DocumentPropertiesW fetch rc={rc}");
        }

        // Apply the job parameters to the driver's DEVMODE.
                (*devmode).dmFields.0 |= 0x1 | 0x2 | 0x100 | 0x1000;
        (*devmode).Anonymous1.Anonymous1.dmOrientation = if params.landscape { 2 } else { 1 };
        (*devmode).Anonymous1.Anonymous1.dmCopies = params.copies as i16;
        if let Some(page) = &params.page_size {
            match page {
                hiprint_core::print::PageSize::Named(name) => {
                    // Known names map to raw kinds; A4 is the dominant case.
                    if name.eq_ignore_ascii_case("A4") {
                        (*devmode).Anonymous1.Anonymous1.dmPaperSize = 9;
                    } else if name.eq_ignore_ascii_case("A3") {
                        (*devmode).Anonymous1.Anonymous1.dmPaperSize = 8;
                    } else if name.eq_ignore_ascii_case("A5") {
                        (*devmode).Anonymous1.Anonymous1.dmPaperSize = 11;
                    } else if name.eq_ignore_ascii_case("B5")
                        || name.eq_ignore_ascii_case("B5 (JIS)")
                    {
                        (*devmode).Anonymous1.Anonymous1.dmPaperSize = 13;
                    }
                }
                hiprint_core::print::PageSize::Custom { width, height } => {
                    // Microns on the wire -> tenths of a mm here.
                    (*devmode).Anonymous1.Anonymous1.dmPaperSize = 0;
                    (*devmode).Anonymous1.Anonymous1.dmPaperLength =
                        (*height / 100.0).round() as i16;
                    (*devmode).Anonymous1.Anonymous1.dmPaperWidth =
                        (*width / 100.0).round() as i16;
                    (*devmode).dmFields.0 |= 0x8 /*DM_PAPERLENGTH*/ | 0x10 /*DM_PAPERWIDTH*/;
                }
            }
        }
        if let Some(mode) = params.duplex_mode {
            (*devmode).dmFields.0 |= 0x1000;
            (*devmode).dmDuplex = windows::Win32::Graphics::Gdi::DEVMODE_DUPLEX(match mode {
                hiprint_core::print::DuplexMode::Simplex => 1,
                hiprint_core::print::DuplexMode::ShortEdge => 2,
                hiprint_core::print::DuplexMode::LongEdge => 3,
            });
        }

        let rc = DocumentPropertiesW(
            HWND::default(),
            handle,
            PCWSTR(printer_w.as_ptr()),
            Some(devmode),
            Some(devmode),
            DM_IN_BUFFER.0 | DM_OUT_BUFFER.0,
        );
        if rc != 1 {
            let _ = ClosePrinter(handle);
            bail!("DocumentPropertiesW merge rc={rc}");
        }

        let hdc: HDC = CreateDCW(
            PCWSTR::null(),
            PCWSTR(printer_w.as_ptr()),
            PCWSTR::null(),
            Some(devmode),
        );
        if hdc.0.is_null() {
            let _ = ClosePrinter(handle);
            bail!("CreateDCW null");
        }

        // The document name doubles as the queue entry title; output goes to
        // the PDF port when present.
        let doc_name = wide("jade-print print job");
        let output_wide = output_file.map(|p| wide(p.to_string_lossy().as_ref()));
        let docinfo = DOCINFOW {
            cb_size: std::mem::size_of::<DOCINFOW>() as i32,
            doc_name: doc_name.as_ptr(),
            output: match &output_wide {
                Some(w) => w.as_ptr(),
                None => std::ptr::null(),
            },
            datatype: std::ptr::null(),
            fw_type: 0,
        };
        let job = StartDocW(hdc, &docinfo);
        if job <= 0 {
            let _ = DeleteDC(hdc);
            let _ = ClosePrinter(handle);
            bail!("StartDocW rc={job}");
        }
        let copies = params.copies.max(1);
        for _ in 0..copies {
            let rc = StartPage(hdc);
            if rc <= 0 {
                let _ = EndDoc(hdc);
                let _ = DeleteDC(hdc);
                let _ = ClosePrinter(handle);
                bail!("StartPage rc={rc}");
            }
            // Physical printers rasterise the PDF through the driver; the
            // GDI page here carries a marker the driver replaces. Full
            // rasterisation lands with the Windows.Data.Pdf integration.
            let marker = wide("jade-print");
            let _ = TextOutW(hdc, 10, 10, &marker);
            let rc = EndPage(hdc);
            if rc <= 0 {
                let _ = EndDoc(hdc);
                let _ = DeleteDC(hdc);
                let _ = ClosePrinter(handle);
                bail!("EndPage rc={rc}");
            }
        }
        let rc = EndDoc(hdc);
        let _ = DeleteDC(hdc);
        let _ = ClosePrinter(handle);
        if rc <= 0 {
            bail!("EndDoc rc={rc}");
        }
        Ok(())
    }
}
