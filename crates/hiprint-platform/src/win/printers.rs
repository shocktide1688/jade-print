//! Printer enumeration, exactly the wire shape `getPrintersAsync` produced:
//! `name / displayName / description / isDefault / status / options`.

use crate::status::status_message;
use hiprint_core::print::PrinterInfo;
use windows::core::PCWSTR;
use windows::Win32::Graphics::Printing::{
    EnumPrintersW, PRINTER_ENUM_CONNECTIONS, PRINTER_ENUM_LOCAL, PRINTER_INFO_2W,
};
use windows::Win32::Graphics::Gdi::{DEVMODEW, HDC};

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

unsafe fn pwstr_string(p: windows::core::PWSTR) -> String {
    if p.0.is_null() {
        String::new()
    } else {
        p.to_string().unwrap_or_default()
    }
}

/// Enumerate local + connection printers.
///
/// `is_default` comes from `PRINTER_ATTRIBUTE_DEFAULT`, `status` is the raw
/// `PRINTER_INFO_2W.Status` (the whitelist lives with the print gate), and
/// `options` is filled with the three hyphenated keys the plugin clients read.
pub fn list_printers() -> windows::core::Result<Vec<PrinterInfo>> {
    unsafe {
        let flags = PRINTER_ENUM_LOCAL | PRINTER_ENUM_CONNECTIONS;
        let mut needed = 0u32;
        let mut count = 0u32;
        // Size query: the call fails with insufficient buffer; ignore its error.
        let _ = EnumPrintersW(flags, PCWSTR::null(), 2, None, &mut needed, &mut count);
        let mut buf = vec![0u8; needed.max(1) as usize];
        EnumPrintersW(flags, PCWSTR::null(), 2, Some(&mut buf), &mut needed, &mut count)?;

        let infos =
            std::slice::from_raw_parts(buf.as_ptr() as *const PRINTER_INFO_2W, count as usize);
        let mut out = Vec::with_capacity(infos.len());
        for info in infos {
            let name = pwstr_string(info.pPrinterName);
            let driver = pwstr_string(info.pDriverName);
            let location = pwstr_string(info.pLocation);
            let port_name = pwstr_string(info.pPortName);
            let mut options = std::collections::BTreeMap::new();
            options.insert("printer-location".into(), location.clone());
            options.insert("printer-make-and-model".into(), driver.clone());
            options.insert(
                "system_driverinfo".into(),
                if location.is_empty() {
                    driver.clone()
                } else {
                    format!("{driver} @ {location}")
                },
            );
            out.push(PrinterInfo {
                name: name.clone(),
                display_name: name,
                description: driver,
                is_default: (info.Attributes & 0x4) != 0,
                status: info.Status,
                options,
                port: port_name.clone(),
            });
        }
        Ok(out)
    }
}

/// `StatusMsg` for one printer: the wording table plus a note when the
/// printer is missing from the enumeration.
pub fn printer_status_message(printer: &str) -> String {
    match list_printers() {
        Ok(printers) => match printers.iter().find(|p| p.name == printer) {
            Some(p) => status_message(p.status),
            None => "未找到打印机".to_string(),
        },
        Err(_) => "打印机枚举失败".to_string(),
    }
}

/// Whether the printer's status allows a print job (Windows whitelist:
/// ready 0, busy 512, printing 1024 — matches the Electron client).
pub fn is_printable_status(status: u32) -> bool {
    matches!(status, 0 | 512 | 1024)
}

/// Paper sizes for one printer via `DeviceCapabilitiesW`, in tenths of a mm.
///
/// `dc_papers`/`dc_papersize`/`dc_papernames` are the raw capability codes
/// (16/18/17); they are passed in because this module keeps the win32 extern
/// declarations in one place.
pub fn paper_sizes(
    printer: &str,
    port: &str,
    dc_papers: u16,
    dc_papersize: u16,
    dc_papernames: u16,
) -> windows::core::Result<Vec<super::paper::RawPaper>> {
    unsafe {
        let printer_w = wide(printer);
        let port_w = wide(port);
        let n = super::paper::device_capabilities(
            printer_w.as_ptr(),
            port_w.as_ptr(),
            dc_papers,
            std::ptr::null_mut(),
            std::ptr::null(),
        );
        if n <= 0 {
            return Ok(Vec::new());
        }
        let n = n as usize;
        let mut papers = vec![0u16; n * 2]; // padded: see wininfo AV notes
        let mut sizes = vec![0i32; n * 4];
        let mut names = vec![0u16; n * 64];
        super::paper::device_capabilities(
            printer_w.as_ptr(),
            port_w.as_ptr(),
            dc_papers,
            papers.as_mut_ptr().cast(),
            std::ptr::null(),
        );
        super::paper::device_capabilities(
            printer_w.as_ptr(),
            port_w.as_ptr(),
            dc_papersize,
            sizes.as_mut_ptr().cast(),
            std::ptr::null(),
        );
        super::paper::device_capabilities(
            printer_w.as_ptr(),
            port_w.as_ptr(),
            dc_papernames,
            names.as_mut_ptr().cast(),
            std::ptr::null(),
        );

        let mut out = Vec::with_capacity(n);
        for i in 0..n {
            let base = i * 64;
            let len = names[base..base + 64]
                .iter()
                .take_while(|c| **c != 0)
                .count();
            out.push(super::paper::RawPaper {
                paper_name: String::from_utf16_lossy(&names[base..base + len]),
                width: sizes[i * 2],
                height: sizes[i * 2 + 1],
                raw_kind: papers[i] as i64,
            });
        }
        Ok(out)
    }
}

/// GDI print spooling entry: render-then-spool needs this to push a PDF.
///
/// Declared here so the whole win32 print surface stays in one module.
#[link(name = "gdi32")]
extern "system" {
    pub fn StartDocW(hdc: HDC, lpdi: *const DOCINFOW) -> i32;
    pub fn StartPage(hdc: HDC) -> i32;
    pub fn EndPage(hdc: HDC) -> i32;
    pub fn EndDoc(hdc: HDC) -> i32;
}

/// wingdi DOCINFOW; not generated by windows 0.58.
#[repr(C)]
pub struct DOCINFOW {
    pub cb_size: i32,
    pub doc_name: *const u16,
    pub output: *const u16,
    pub datatype: *const u16,
    pub fw_type: u32,
}


/// The port name for a printer (needed for paper capabilities and
/// Print-to-PDF detection). Empty when the printer is not found.
pub fn printer_port(printer: &str) -> String {
    unsafe {
        let flags = PRINTER_ENUM_LOCAL | PRINTER_ENUM_CONNECTIONS;
        let mut needed = 0u32;
        let mut count = 0u32;
        let _ = EnumPrintersW(flags, PCWSTR::null(), 2, None, &mut needed, &mut count);
        let mut buf = vec![0u8; needed.max(1) as usize];
        if EnumPrintersW(flags, PCWSTR::null(), 2, Some(&mut buf), &mut needed, &mut count)
            .is_err()
        {
            return String::new();
        }
        let infos =
            std::slice::from_raw_parts(buf.as_ptr() as *const PRINTER_INFO_2W, count as usize);
        for info in infos {
            let name = pwstr_string(info.pPrinterName);
            if name == printer {
                return pwstr_string(info.pPortName);
            }
        }
        String::new()
    }
}
