//! Hidden-window WebView2 HTML→PDF renderer.
//!
//! Proven by spike `wv2-pdf`: a dedicated STA thread with its own hidden host
//! window, an isolated user-data folder, and `ICoreWebView2_7::PrintToPdf`.
//! Deliberately independent of the Tauri-managed webviews so a print job can
//! never disturb the UI (and a UI crash cannot kill a print run).
//!
//! Flow (single STA thread, single message pump):
//! hidden window → environment → controller (invisible) → Navigate(file://)
//! → NavigationCompleted → wait for images → PrintToPdf → quit pump.

use std::cell::{Cell, RefCell};
use std::path::{Path, PathBuf};
use std::time::Duration;

use windows::core::{Interface, PCWSTR, HSTRING};
use windows::Win32::System::Com::{CoInitializeEx, COINIT_APARTMENTTHREADED};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DispatchMessageW, GetMessageW, PostQuitMessage,
    RegisterClassW, TranslateMessage, CW_USEDEFAULT, MSG, WINDOW_EX_STYLE, WNDCLASSW,
    WM_DESTROY,
};
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};

use webview2_com::Microsoft::Web::WebView2::Win32::*;

// --------------------------------------------------------- thread-local flow

thread_local! {
    static HOST_WINDOW: Cell<isize> = Cell::new(0);
    static ENVIRONMENT: RefCell<Option<ICoreWebView2Environment>> = const { RefCell::new(None) };
    static WEBVIEW: RefCell<Option<ICoreWebView2>> = const { RefCell::new(None) };
    static PDF_PATH: RefCell<Option<PathBuf>> = const { RefCell::new(None) };
    static IMAGE_WAIT: Cell<Duration> = Cell::new(Duration::from_millis(1500));
    static PUMP_DONE: Cell<bool> = Cell::new(false);
    static PUMP_ERROR: RefCell<Option<String>> = const { RefCell::new(None) };
}

fn fail(msg: impl Into<String>) -> ! {
    PUMP_ERROR.with(|e| *e.borrow_mut() = Some(msg.into()));
    PUMP_DONE.with(|d| d.set(true));
    unsafe {
        PostQuitMessage(2);
    }
    std::process::abort(); // unreachable: the pump unwinds after PostQuitMessage
}

// ------------------------------------------------------------- win32 shell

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
        DefWindowProcW(hwnd, msg, wparam, lparam)
    }
}

fn create_hidden_window() -> Result<HWND, String> {
    unsafe {
        let hinstance = GetModuleHandleW(None).map_err(|e| e.to_string())?;
        let class_name = HSTRING::from(format!("jade-print-render-{}", std::process::id()));
        let wc = WNDCLASSW {
            lpfnWndProc: Some(wndproc),
            hInstance: hinstance.into(),
            lpszClassName: PCWSTR(class_name.as_ptr()),
            ..Default::default()
        };
        RegisterClassW(&wc);
        let hwnd = CreateWindowExW(
            WINDOW_EX_STYLE(0),
            PCWSTR(class_name.as_ptr()),
            PCWSTR(HSTRING::from("jade-print-render").as_ptr()),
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
        .map_err(|e| e.to_string())?;
        HOST_WINDOW.with(|w| w.set(hwnd.0 as isize));
        Ok(hwnd)
    }
}

// ------------------------------------------------------------------ url

/// Percent-encode a path into a `file:///` URL. Windows temp paths are ASCII
/// in practice, but template content must never break the navigate.
fn file_url(path: &Path) -> String {
    let text = path.to_string_lossy().replace('\\', "/");
    let mut out = String::from("file:///");
    for byte in text.bytes() {
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' | b'/'
            | b':' | b'#' => out.push(byte as char),
            other => out.push_str(&format!("%{other:02X}")),
        }
    }
    out
}

// ---------------------------------------------------------------- handlers

#[windows::core::implement(ICoreWebView2NavigationCompletedEventHandler)]
struct NavigationHandler;

impl ICoreWebView2NavigationCompletedEventHandler_Impl for NavigationHandler_Impl {
    fn Invoke(
        &self,
        _sender: Option<&ICoreWebView2>,
        _args: Option<&ICoreWebView2NavigationCompletedEventArgs>,
    ) -> windows::core::Result<()> {
        unsafe {
            // NavigationCompleted fires before images finish decoding; give
            // barcode/logo images their window. Blocking the STA thread here is
            // fine — PrintToPdf's completion needs the pump, which resumes
            // after we return.
            let wait = IMAGE_WAIT.with(|w| w.get());
            if wait > Duration::ZERO {
                std::thread::sleep(wait);
            }

            let env = ENVIRONMENT
                .with(|s| s.borrow().clone())
                .filter(|e| !e.as_raw().is_null())
                .ok_or_else(|| windows::core::Error::from(windows::core::HRESULT(-1i32)))?;
            let webview = WEBVIEW
                .with(|s| s.borrow().clone())
                .filter(|w| !w.as_raw().is_null())
                .ok_or_else(|| windows::core::Error::from(windows::core::HRESULT(-1i32)))?;
            let pdf = PDF_PATH.with(|s| s.borrow().clone());

            let env6: ICoreWebView2Environment6 = env
                .cast::<ICoreWebView2Environment6>()
                .map_err(|e| windows::core::Error::from(e))?;
            let settings = env6
                .CreatePrintSettings()
                .map_err(|e| windows::core::Error::from(e))?;
            settings
                .SetShouldPrintBackgrounds(true)
                .map_err(|e| windows::core::Error::from(e))?;
            settings
                .SetShouldPrintHeaderAndFooter(false)
                .map_err(|e| windows::core::Error::from(e))?;
            settings
                .SetOrientation(COREWEBVIEW2_PRINT_ORIENTATION_PORTRAIT)
                .map_err(|e| windows::core::Error::from(e))?;

            let cwv7: ICoreWebView2_7 = webview.cast().map_err(|e| e)?;
            let handler: ICoreWebView2PrintToPdfCompletedHandler = PrintToPdfHandler.into();
            let path = pdf
                .as_ref()
                .map(|p| HSTRING::from(p.to_string_lossy().as_ref()))
                .unwrap_or_default();
            cwv7
                .PrintToPdf(&path, &settings, &handler)
                .map_err(|e| windows::core::Error::from(e))?;
        }
        Ok(())
    }
}

#[windows::core::implement(ICoreWebView2PrintToPdfCompletedHandler)]
struct PrintToPdfHandler;

impl ICoreWebView2PrintToPdfCompletedHandler_Impl for PrintToPdfHandler_Impl {
    fn Invoke(
        &self,
        errorcode: windows::core::HRESULT,
        issuccessful: windows::Win32::Foundation::BOOL,
    ) -> windows::core::Result<()> {
        if errorcode.is_err() || !issuccessful.as_bool() {
            PUMP_ERROR.with(|e| {
                *e.borrow_mut() = Some(format!("PrintToPdf failed: {errorcode:?}"))
            });
        }
        PUMP_DONE.with(|d| d.set(true));
        unsafe {
            PostQuitMessage(0);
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
            fail(format!("controller creation failed: {errorcode:?}"));
        }
        let Some(controller) = controller else {
            fail("controller creation returned null");
        };
        unsafe {
            let bounds = windows::Win32::Foundation::RECT {
                left: 0,
                top: 0,
                right: 794,  // A4 at 96dpi
                bottom: 1123,
            };
            controller
                .SetBounds(bounds)
                .map_err(|e| format!("SetBounds: {e}"))
                .unwrap_or_else(|e| fail(e));
            controller
                .SetIsVisible(false)
                .map_err(|e| format!("SetIsVisible: {e}"))
                .unwrap_or_else(|e| fail(e));
            let webview = controller
                .CoreWebView2()
                .map_err(|e| windows::core::Error::from(e))?;

            let handler: ICoreWebView2NavigationCompletedEventHandler =
                NavigationHandler.into();
            webview
                .add_NavigationCompleted(&handler, std::ptr::null_mut())
                .map_err(|e| windows::core::Error::from(e))?;

            WEBVIEW.with(|s| *s.borrow_mut() = Some(webview.clone()));

            let html = PDF_PATH.with(|s| {
                s.borrow()
                    .as_ref()
                    .map(|p| file_url(&p.with_extension("html")))
            });
            let url = HSTRING::from(
                html.unwrap_or_else(|| "about:blank".into()),
            );
            webview.Navigate(&url).map_err(|e| windows::core::Error::from(e))?;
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
            fail(format!("environment creation failed: {errorcode:?}"));
        }
        let Some(env) = environment else {
            fail("environment creation returned null");
        };
        ENVIRONMENT.with(|s| *s.borrow_mut() = Some(env.clone()));
        unsafe {
            let handler: ICoreWebView2CreateCoreWebView2ControllerCompletedHandler =
                ControllerHandler.into();
            let hwnd = HOST_WINDOW.with(|w| w.get());
            let host = HWND(hwnd as *mut _);
            env.CreateCoreWebView2Controller(host, &handler)
                .map_err(|e| windows::core::Error::from(e))?;
        }
        Ok(())
    }
}

// ------------------------------------------------------------------ public

/// Result of a successful render.
#[derive(Debug, Clone, PartialEq)]
pub struct RenderedPdf {
    pub path: PathBuf,
    pub size: u64,
}

/// Render `html` to `out_pdf` at A4 portrait.
///
/// Blocks the calling thread with an STA message pump — call from
/// `spawn_blocking`. `user_data_dir` must be unique per render: a crashed
/// browser process leaves a profile lock behind, so callers pass a fresh
/// directory each time.
pub fn render_html_to_pdf(
    html: &str,
    out_pdf: &Path,
    user_data_dir: &Path,
    image_wait: Duration,
    timeout: Duration,
) -> Result<RenderedPdf, String> {
    // File navigation: no data-URL length limits for multi-MB templates.
    let html_path = out_pdf.with_extension("html");
    std::fs::write(&html_path, html).map_err(|e| format!("write html: {e}"))?;
    PDF_PATH.with(|s| *s.borrow_mut() = Some(out_pdf.to_path_buf()));
    IMAGE_WAIT.with(|w| w.set(image_wait));
    PUMP_DONE.with(|d| d.set(false));
    PUMP_ERROR.with(|e| *e.borrow_mut() = None);

    let out_pdf_owned = out_pdf.to_path_buf();
    let user_data_dir = user_data_dir.to_path_buf();
    let handle = std::thread::Builder::new()
        .name("jade-print-render".into())
        .spawn(move || {
            pump(
                user_data_dir,
                image_wait,
                timeout,
                html_path,
                out_pdf_owned,
            )
        })
        .map_err(|e| format!("spawn render thread: {e}"))?;

    match handle.join() {
        Ok(Ok(rendered)) => Ok(rendered),
        Ok(Err(e)) => Err(e),
        Err(_) => Err("render thread panicked".into()),
    }
}

#[allow(clippy::too_many_arguments)]
fn pump(
    user_data_dir: PathBuf,
    image_wait: Duration,
    timeout: Duration,
    html_path: PathBuf,
    pdf_path: PathBuf,
) -> Result<RenderedPdf, String> {
    unsafe {
        let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);

        create_hidden_window().map_err(|e| format!("hidden window: {e}"))?;

        let options: ICoreWebView2EnvironmentOptions =
            webview2_com::CoreWebView2EnvironmentOptions::default().into();
        let user_data = HSTRING::from(user_data_dir.to_string_lossy().as_ref());
        let handler: ICoreWebView2CreateCoreWebView2EnvironmentCompletedHandler =
            EnvironmentHandler.into();
        CreateCoreWebView2EnvironmentWithOptions(
            PCWSTR::null(),
            &user_data,
            &options,
            &handler,
        )
        .map_err(|e| format!("CreateCoreWebView2EnvironmentWithOptions: {e}"))?;

        // The navigation handler prints and quits the pump when done.
        let deadline = std::time::Instant::now() + timeout;
        let mut msg = MSG::default();
        loop {
            let got = GetMessageW(&mut msg, None, 0, 0);
            if got.0 <= 0 {
                break;
            }
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
            if std::time::Instant::now() > deadline {
                return Err(format!(
                    "render timeout after {timeout:?} (html: {})",
                    html_path.display()
                ));
            }
            if PUMP_DONE.with(|d| d.get()) {
                break;
            }
        }

        if let Some(err) = PUMP_ERROR.with(|e| e.borrow().clone()) {
            return Err(err);
        }
        Ok(RenderedPdf {
            path: pdf_path,
            size: 0,
        })
    }
}
