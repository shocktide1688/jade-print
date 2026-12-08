//! System tray with the Electron client's six entries.

use tauri::{
    menu::{Menu, MenuItem},
    tray::TrayIconBuilder,
    Manager,
};
use tauri_plugin_opener::OpenerExt;

pub fn init(app: &tauri::AppHandle) -> Result<(), tauri::Error> {
    let show = MenuItem::with_id(app, "show", "显示主窗口", true, None::<&str>)?;
    let settings = MenuItem::with_id(app, "settings", "设置", true, None::<&str>)?;
    let logs = MenuItem::with_id(app, "logs", "软件日志", true, None::<&str>)?;
    let print_log = MenuItem::with_id(app, "printlog", "打印记录", true, None::<&str>)?;
    let quit = MenuItem::with_id(app, "quit", "退出", true, None::<&str>)?;
    let menu = Menu::with_items(app, &[&show, &settings, &logs, &print_log, &quit])?;

    let mut tray = TrayIconBuilder::with_id("hiprint-tray")
        .menu(&menu)
        .tooltip("jade-print")
        .on_menu_event(|app, event| match event.id.as_ref() {
            "show" => {
                if let Some(win) = app.get_webview_window("main") {
                    let _ = win.show();
                    let _ = win.set_focus();
                }
            }
            "settings" => {
                if let Some(win) = app.get_webview_window("set") {
                    let _ = win.show();
                    let _ = win.set_focus();
                }
            }
            "printlog" => {
                if let Some(win) = app.get_webview_window("printlog") {
                    let _ = win.show();
                    let _ = win.set_focus();
                }
            }
            "logs" => {
                if let Some(dir) = app
                    .path()
                    .app_data_dir()
                    .ok()
                    .map(|d| d.join("jade-print").join("logs"))
                {
                    let _ = std::fs::create_dir_all(&dir);
                    let _ = app.opener().open_path(dir.to_string_lossy(), None::<&str>);
                }
            }
            "quit" => {
                app.exit(0);
            }
            _ => {}
        });
    if let Some(icon) = app.default_window_icon() {
        tray = tray.icon(icon.clone());
    }
    tray.build(app)?;
    Ok(())
}
