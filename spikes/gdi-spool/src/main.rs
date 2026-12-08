//! GDI spooling spike: DEVMODE control + StartDoc/StartPage/TextOut/EndDoc.
//! Success prints `SPOOL-OK ...` and writes it to %TEMP%\gdi-spike-result.txt.

use windows::core::{PCWSTR, PWSTR};
use windows::Win32::Foundation::HWND;
use windows::Win32::Graphics::Gdi::{
    CreateDCW, DeleteDC, DEVMODEW, DM_IN_BUFFER, DM_OUT_BUFFER, TextOutW, HDC,
};
use windows::Win32::Graphics::Printing::{
    ClosePrinter, DocumentPropertiesW, OpenPrinterW, PRINTER_DEFAULTSW,
};

#[repr(C)]
struct DOCINFOW {
    cb_size: i32,
    doc_name: *const u16,
    output: *const u16,
    datatype: *const u16,
    fw_type: u32,
}

#[link(name = "gdi32")]
extern "system" {
    fn StartDocW(hdc: HDC, lpdi: *const DOCINFOW) -> i32;
    fn StartPage(hdc: HDC) -> i32;
    fn EndPage(hdc: HDC) -> i32;
    fn EndDoc(hdc: HDC) -> i32;
}

const PRINTER: &str = "Microsoft Print to PDF";

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

fn write_result(line: &str) {
    let path = std::path::PathBuf::from(std::env::var("TEMP").unwrap_or_default())
        .join("gdi-spike-result.txt");
    let _ = std::fs::write(path, line);
}

macro_rules! die {
    ($($arg:tt)*) => {{
        let line = format!("SPIKE-FAIL {}", format_args!($($arg)*));
        println!("{line}");
        write_result(&line);
        std::process::exit(2);
    }};
}

fn main() {
    unsafe {
        let printer_w = wide(PRINTER);

        let mut handle = Default::default();
        let defaults = PRINTER_DEFAULTSW {
            pDatatype: PWSTR::null(),
            pDevMode: std::ptr::null_mut(),
            DesiredAccess: windows::Win32::Graphics::Printing::PRINTER_ACCESS_USE.into(),
        };
        OpenPrinterW(PCWSTR(printer_w.as_ptr()), &mut handle, Some(&defaults))
            .unwrap_or_else(|e| die!("OpenPrinterW: {e}"));

        // fMode = 0: return value is the required DEVMODE buffer size.
        let needed = DocumentPropertiesW(
            HWND::default(),
            handle,
            PCWSTR(printer_w.as_ptr()),
            None,
            None,
            0,
        );
        if needed <= 0 {
            die!("size query rc={needed}");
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
            // IDOK (1) means success.
            die!("fetch rc={rc}");
        }

        // Portrait, A4 (golden raw=9), two copies.
        (*devmode).dmFields.0 |= 0x1 | 0x2 | 0x100;
        (*devmode).Anonymous1.Anonymous1.dmOrientation = 1;
        (*devmode).Anonymous1.Anonymous1.dmPaperSize = 9;
        (*devmode).Anonymous1.Anonymous1.dmCopies = 2;

        let rc = DocumentPropertiesW(
            HWND::default(),
            handle,
            PCWSTR(printer_w.as_ptr()),
            Some(devmode),
            Some(devmode),
            DM_IN_BUFFER.0 | DM_OUT_BUFFER.0,
        );
        if rc != 1 {
            die!("merge rc={rc} (IDOK=1 is success)");
        }

        let hdc: HDC = CreateDCW(
            PCWSTR::null(),
            PCWSTR(printer_w.as_ptr()),
            PCWSTR::null(),
            Some(devmode),
        );
        if hdc.0.is_null() {
            die!("CreateDCW null");
        }

        let out = wide(
            std::path::PathBuf::from(std::env::var("TEMP").unwrap_or_default())
                .join("gdi-spike-out.pdf")
                .to_string_lossy()
                .as_ref(),
        );
        let doc_name = wide("hiprint-spike-job");
        let docinfo = DOCINFOW {
            cb_size: std::mem::size_of::<DOCINFOW>() as i32,
            doc_name: doc_name.as_ptr(),
            output: out.as_ptr(),
            datatype: std::ptr::null(),
            fw_type: 0,
        };
        let job = StartDocW(hdc, &docinfo);
        if job <= 0 {
            die!("StartDocW rc={job}");
        }
        let rc = StartPage(hdc);
        if rc <= 0 {
            die!("StartPage rc={rc}");
        }
        let text = wide("hiprint spike 中文打印测试 A4 copies=2");
        if !TextOutW(hdc, 100, 100, &text).as_bool() {
            die!("TextOutW");
        }
        let rc = EndPage(hdc);
        if rc <= 0 {
            die!("EndPage rc={rc}");
        }
        let rc = EndDoc(hdc);
        if rc <= 0 {
            die!("EndDoc rc={rc}");
        }
        let _ = ClosePrinter(handle);
        let _ = DeleteDC(hdc);

        let size = std::fs::metadata(
            std::path::PathBuf::from(std::env::var("TEMP").unwrap_or_default())
                .join("gdi-spike-out.pdf"),
        )
        .map(|m| m.len())
        .unwrap_or(0);
        if size == 0 {
            die!("output pdf missing/empty");
        }
        let line = format!("SPOOL-OK job={job} pdf={size}B paper=A4 copies=2 portrait");
        println!("{line}");
        write_result(&line);
    }
}
