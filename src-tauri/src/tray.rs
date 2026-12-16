//! System tray.
//!
//! ## Why closing does not exit
//!
//! Chronos runs a background scheduler. Closing the window and killing the
//! process would silently stop every backup — the user would find out when
//! they needed a restore. So the close button **hides** the window, and the
//! process keeps running with its icon in the notification area.
//!
//! Exiting is a deliberate choice made from the tray menu.
//!
//! ## Why the menu is a window, not a native menu
//!
//! A native tray context menu is drawn by the shell: no rounded corners, no
//! custom colours, no hover states — it looks like Windows 7 next to the rest
//! of this UI. Instead the tray opens a borderless, always-on-top Tauri window
//! that renders the menu in HTML, positioned next to the cursor.

use tauri::{
    menu::MenuBuilder,
    tray::{MouseButton, MouseButtonState, TrayIconBuilder, TrayIconEvent},
    AppHandle, Manager, Runtime,
};

/// Label of the small menu window.
const MENU_LABEL: &str = "tray-menu";

/// Set up the tray icon and its behaviour.
pub fn init<R: Runtime>(app: &AppHandle<R>) -> tauri::Result<()> {
    let menu = MenuBuilder::new(app).text("placeholder", "").build()?;

    TrayIconBuilder::with_id("chronos-tray")
        .icon(tauri::image::Image::from_bytes(include_bytes!(
            "../icons/tray.png"
        ))?)
        .tooltip("Snapstrata — 备份守护中")
        // the menu is drawn by us; the native one stays empty
        .menu(&menu)
        .show_menu_on_left_click(false)
        .on_tray_icon_event(|tray, event| {
            let app = tray.app_handle().clone();
            match event {
                TrayIconEvent::Click {
                    button: MouseButton::Left,
                    button_state: MouseButtonState::Up,
                    ..
                } => {
                    // left click brings the main window back
                    show_main(&app);
                }
                TrayIconEvent::Click {
                    button: MouseButton::Right,
                    button_state: MouseButtonState::Up,
                    position,
                    ..
                } => {
                    open_menu(&app, position.x, position.y);
                }
                _ => {}
            }
        })
        .on_menu_event(|_, _| {})
        .build(app)?;

    Ok(())
}

/// Show (or restore) the main window.
pub fn show_main<R: Runtime>(app: &AppHandle<R>) {
    if let Some(win) = app.get_webview_window("main") {
        let _ = win.show();
        let _ = win.unminimize();
        let _ = win.set_focus();
    }
}

/// Open the styled menu next to the tray icon.
///
/// The window is created once and then just moved and shown; creating a new
/// window per click would flicker and leak.
pub fn open_menu<R: Runtime>(app: &AppHandle<R>, x: f64, y: f64) {
    // Must match tauri.conf.json for this window: too short and the last
    // item (退出应用) gets clipped.
    const MENU_W: f64 = 176.0;
    const MENU_H: f64 = 164.0;

    // A tray at the bottom of the screen must open *above* the cursor.
    let scale = app
        .get_webview_window("main")
        .and_then(|w| w.scale_factor().ok())
        .unwrap_or(1.0);

    let monitor_bottom = app
        .get_webview_window("main")
        .and_then(|w| w.current_monitor().ok().flatten())
        .map(|m| (m.position().y + m.size().height as i32) as f64)
        .unwrap_or(f64::MAX);

    let open_up = y + MENU_H * scale > monitor_bottom;

    let px = x - (MENU_W * scale);
    let py = if open_up { y - MENU_H * scale } else { y };

    let win = match app.get_webview_window(MENU_LABEL) {
        Some(w) => w,
        None => {
            let w = tauri::WebviewWindowBuilder::new(
                app,
                MENU_LABEL,
                tauri::WebviewUrl::App("index.html?tray=1".into()),
            )
            .title("Snapstrata")
            .inner_size(MENU_W, MENU_H)
            .decorations(false)
            .transparent(false)
            .always_on_top(true)
            .skip_taskbar(true)
            .resizable(false)
            .shadow(true)
            .visible(false)
            .build()
            .ok();
            match w {
                Some(w) => w,
                None => return,
            }
        }
    };

    // Round the window with the OS's own corner radius.
    //
    // A transparent window would let the webview draw a rounded card, but
    // WebView2 puts a grey backdrop behind a transparent undecorated window
    // on Windows 11 — that was the black mask. Asking DWM for rounded corners
    // keeps the window opaque (no mask) and still clips it to a 8px radius.
    #[cfg(windows)]
    {
        if let Ok(handle) = win.hwnd() {
            use windows::Win32::Graphics::Dwm::{
                DwmSetWindowAttribute, DWMWA_WINDOW_CORNER_PREFERENCE, DWMWCP_ROUNDSMALL,
            };
            unsafe {
                let pref = DWMWCP_ROUNDSMALL;
                let _ = DwmSetWindowAttribute(
                    windows::Win32::Foundation::HWND(handle.0),
                    DWMWA_WINDOW_CORNER_PREFERENCE,
                    &pref as *const _ as *const core::ffi::c_void,
                    std::mem::size_of_val(&pref) as u32,
                );
            }
        }
    }

    let _ = win.set_position(tauri::PhysicalPosition::new(px as i32, py as i32));
    let _ = win.show();
    let _ = win.set_focus();
}