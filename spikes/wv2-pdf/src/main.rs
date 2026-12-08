//! WebView2 PrintToPdf spike.
//!
//! Answers Phase 0 question #1: can a hidden WebView2 render an HTML document
//! and produce a PDF via ICoreWebView2_16::PrintToPdfAsync, comparable to what
//! Electron's `webContents.printToPDF` gives us?
//!
//! Flow: hidden window -> environment -> controller (IsVisible=false) ->
//! navigate to inline HTML -> NavigationCompleted -> PrintToPdfAsync -> exit.
//!
//! On success prints `PDF-OK <size> <header>`; any failure prints
//! `SPIKE-FAIL <reason>` and exits non-zero.

use std::cell::Cell;
use std::path::PathBuf;
use std::ptr;


use webview2_com::Microsoft::Web::WebView2::Win32::*;
use windows::core::{Interface, HSTRING, PCWSTR};
use windows::Win32::Foundation::{E_FAIL, HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DispatchMessageW, GetMessageW, PostQuitMessage,
    RegisterClassW, TranslateMessage, CW_USEDEFAULT, MSG, WINDOW_EX_STYLE, WNDCLASSW,
    WM_CLOSE, WM_DESTROY,
};

// --------------------------------------------------------------------------
// shared state (all WebView2 callbacks arrive on the STA main thread)
// --------------------------------------------------------------------------

thread_local! {
    static STATE: Cell<Flow> = Cell::new(Flow::Boot);
}

#[derive(Clone, Copy, PartialEq)]
enum Flow {
    Boot,
    Done,
    Failed,
}

static mut ENV: Option<ICoreWebView2Environment> = None;
static mut WEBVIEW: Option<ICoreWebView2> = None;
static mut CONTROLLER: Option<ICoreWebView2Controller> = None;

fn pdf_path() -> PathBuf {
    let tmp = std::env::var("TEMP").unwrap_or_else(|_| r"C:\Windows\Temp".into());
    PathBuf::from(tmp).join("wv2-spike-out.pdf")
}

const HTML: &str = r#"<!DOCTYPE html>
<html><head><meta charset="utf-8"><style>
  @page { size: A4; margin: 0; }
  body { margin: 0; font-family: "Microsoft YaHei"; padding: 24px; }
  h1 { font-size: 22px; }
  table { width: 100%; border-collapse: collapse; margin-top: 12px; }
  th, td { border: 1px solid #333; padding: 6px 10px; font-size: 14px; }
  th { background: #eee; }
  .band { height: 28px; background: #2b7de1; margin-top: 12px; }
</style></head>
<body>
  <h1>结账单 / Receipt #A-1024</h1>
  <div>日期：2026-12-08　金额合计：¥1,234.56</div>
  <table>
    <tr><th>商品</th><th>数量</th><th>单价</th></tr>
    <tr><td>拿铁（大杯）</td><td>2</td><td>¥28.00</td></tr>
    <tr><td>可颂</td><td>1</td><td>¥12.50</td></tr>
  </table>
  <div class="band"></div>
</body></html>"#;

fn write_result(line: &str) {
    let path = PathBuf::from(std::env::var("TEMP").unwrap_or_default())
        .join("wv2-spike-result.txt");
    let _ = std::fs::write(path, line);
}

fn fail(reason: &str) -> ! {
    println!("SPIKE-FAIL {reason}");
    write_result(&format!("SPIKE-FAIL {reason}"));
    use std::io::Write;
    let _ = std::io::stdout().flush();
    unsafe {
        PostQuitMessage(2);
    }
    STATE.with(|s| s.set(Flow::Failed));
    std::process::exit(2);
}

// --------------------------------------------------------------------------
// handlers
// --------------------------------------------------------------------------

#[windows::core::implement(ICoreWebView2PrintToPdfCompletedHandler)]
struct PrintToPdfHandler;

impl ICoreWebView2PrintToPdfCompletedHandler_Impl for PrintToPdfHandler_Impl {
    fn Invoke(
        &self,
        errorcode: windows::core::HRESULT,
        issuccessful: windows::Win32::Foundation::BOOL,
    ) -> windows::core::Result<()> {
        let ok = errorcode.is_ok() && issuccessful.as_bool();
        if !ok {
            fail("PrintToPdfAsync reported failure");
        }
        let path = pdf_path();
        let bytes = std::fs::read(&path).unwrap_or_default();
        let header = String::from_utf8_lossy(&bytes[..bytes.len().min(8)]).into_owned();
        println!("PDF-OK {} bytes header={header:?}", bytes.len());
        write_result(&format!("PDF-OK {} bytes header={header:?}", bytes.len()));
        use std::io::Write;
        let _ = std::io::stdout().flush();
        STATE.with(|s| s.set(Flow::Done));
        unsafe {
            PostQuitMessage(0);
        }
        Ok(())
    }
}

#[windows::core::implement(ICoreWebView2NavigationCompletedEventHandler)]
struct NavigationCompletedHandler;

impl ICoreWebView2NavigationCompletedEventHandler_Impl for NavigationCompletedHandler_Impl {
    fn Invoke(
        &self,
        _sender: Option<&ICoreWebView2>,
        _args: Option<&ICoreWebView2NavigationCompletedEventArgs>,
    ) -> windows::core::Result<()> {
        unsafe {
            let env = ENV.as_ref().expect("env");
            let webview = WEBVIEW.as_ref().expect("webview");
            let env6: ICoreWebView2Environment6 = env.cast().expect("env6");
            let settings = env6.CreatePrintSettings().expect("print settings");
            // A4 in inches.
            let _ = settings.SetPageWidth(8.27);
            let _ = settings.SetPageHeight(11.69);
            let _ = settings.SetShouldPrintBackgrounds(true);
            let _ = settings.SetShouldPrintHeaderAndFooter(false);
            let _ = settings.SetOrientation(COREWEBVIEW2_PRINT_ORIENTATION_PORTRAIT);
            let cwv7: ICoreWebView2_7 = webview.cast().expect("webview_7");
            let handler: ICoreWebView2PrintToPdfCompletedHandler = PrintToPdfHandler.into();
            let path = HSTRING::from(pdf_path().to_string_lossy().as_ref());
            cwv7
                .PrintToPdf(&path, &settings, &handler)
                .expect("PrintToPdf");
        }
        Ok(())
    }
}

#[windows::core::implement(ICoreWebView2CreateCoreWebView2ControllerCompletedHandler)]
struct ControllerHandler;

impl ICoreWebView2CreateCoreWebView2ControllerCompletedHandler_Impl
    for ControllerHandler_Impl
{
    fn Invoke(
        &self,
        errorcode: windows::core::HRESULT,
        controller: Option<&ICoreWebView2Controller>,
    ) -> windows::core::Result<()> {
        if errorcode.is_err() {
            fail(&format!("controller creation failed: {errorcode:?}"));
        }
        unsafe {
            let controller = controller
                .ok_or_else(|| windows::core::Error::from(E_FAIL))?
                .clone();
            let bounds = RECT {
                left: 0,
                top: 0,
                right: 794,
                bottom: 1123,
            };
            controller.SetBounds(bounds)?;
            // Hidden window + hidden controller: does PrintToPdf still work?
            controller.SetIsVisible(false)?;
            let webview = controller.CoreWebView2().expect("webview");
            let handler: ICoreWebView2NavigationCompletedEventHandler =
                NavigationCompletedHandler.into();
            webview
                .add_NavigationCompleted(&handler, std::ptr::null_mut())
                .expect("add_NavigationCompleted");
            let html = HSTRING::from(
                format!("data:text/html;charset=utf-8,{}", urlencoding_lite(HTML)),
            );
            webview.Navigate(&html).expect("navigate");
            WEBVIEW = Some(webview);
            CONTROLLER = Some(controller);
        }
        Ok(())
    }
}

#[windows::core::implement(ICoreWebView2CreateCoreWebView2EnvironmentCompletedHandler)]
struct EnvironmentHandler;

impl ICoreWebView2CreateCoreWebView2EnvironmentCompletedHandler_Impl
    for EnvironmentHandler_Impl
{
    fn Invoke(
        &self,
        errorcode: windows::core::HRESULT,
        environment: Option<&ICoreWebView2Environment>,
    ) -> windows::core::Result<()> {
        if errorcode.is_err() {
            fail(&format!("environment creation failed: {errorcode:?}"));
        }
        unsafe {
            let env = environment
                .ok_or_else(|| windows::core::Error::from(E_FAIL))?
                .clone();
            let handler: ICoreWebView2CreateCoreWebView2ControllerCompletedHandler =
                ControllerHandler.into();
            // The hidden host window created in main().
            let hwnd = HWND(HOST_WINDOW.with(|w| w.get()));
            env.CreateCoreWebView2Controller(hwnd, &handler)?;
            ENV = Some(env);
        }
        Ok(())
    }
}

thread_local! {
    static HOST_WINDOW: Cell<*mut std::ffi::c_void> = Cell::new(ptr::null_mut());
}

// --------------------------------------------------------------------------
// host window + message pump
// --------------------------------------------------------------------------

extern "system" fn wndproc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    unsafe {
        if msg == WM_DESTROY {
            PostQuitMessage(0);
            return LRESULT(0);
        }
        if msg == WM_CLOSE {
            PostQuitMessage(0);
            return LRESULT(0);
        }
        DefWindowProcW(hwnd, msg, wparam, lparam)
    }
}

/// Minimal percent-encoding so the data URL survives.
fn urlencoding_lite(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for byte in s.bytes() {
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' | b'/' | b':'
            | b'?' | b'&' | b'=' | b'#' | b'%' => out.push(byte as char),
            other => out.push_str(&format!("%{other:02X}")),
        }
    }
    out
}

fn main() {
    unsafe {
        // WebView2 requires STA COM before environment creation.
        // S_FALSE (already initialized) is fine too.
        let _ = windows::Win32::System::Com::CoInitializeEx(
            None,
            windows::Win32::System::Com::COINIT_APARTMENTTHREADED,
        );
        let hinstance = GetModuleHandleW(None).expect("module handle");
        let class_name = HSTRING::from("wv2_spike_host");
        let wc = WNDCLASSW {
            lpfnWndProc: Some(wndproc),
            hInstance: hinstance.into(),
            lpszClassName: PCWSTR(class_name.as_ptr()),
            ..Default::default()
        };
        RegisterClassW(&wc);

        // WS_OVERLAPPEDWINDOW without WS_VISIBLE: created hidden.
        let hwnd = CreateWindowExW(
            WINDOW_EX_STYLE(0),
            PCWSTR(class_name.as_ptr()),
            PCWSTR(HSTRING::from("wv2-spike").as_ptr()),
            windows::Win32::UI::WindowsAndMessaging::WS_OVERLAPPEDWINDOW,
            CW_USEDEFAULT,
            CW_USEDEFAULT,
            800,
            1123,
            None,
            None,
            hinstance,
            None,
        )
        .expect("CreateWindowExW");
        HOST_WINDOW.with(|w| w.set(hwnd.0));

        let options: ICoreWebView2EnvironmentOptions =
            webview2_com::CoreWebView2EnvironmentOptions::default().into();
        let user_data = HSTRING::from(format!(
            r"{}\wv2-spike-profile",
            std::env::var("TEMP").unwrap_or_else(|_| r"C:\Windows\Temp".into())
        ));
        let handler: ICoreWebView2CreateCoreWebView2EnvironmentCompletedHandler =
            EnvironmentHandler.into();
        CreateCoreWebView2EnvironmentWithOptions(
            PCWSTR::null(),
            &user_data,
            &options,
            &handler,
        )
        .expect("CreateCoreWebView2EnvironmentWithOptions");

        // Safety deadline: kill ourselves if nothing happens in 45s.
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(45);
        let mut msg = MSG::default();
        loop {
            let got = GetMessageW(&mut msg, None, 0, 0);
            if got.0 <= 0 {
                break;
            }
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
            if std::time::Instant::now() > deadline {
                fail("timeout waiting for WebView2 flow");
            }
        }

        match STATE.with(|s| s.get()) {
            Flow::Done => {
                println!("exit 0");
            }
            _ => fail("flow did not complete"),
        }
    }
}
