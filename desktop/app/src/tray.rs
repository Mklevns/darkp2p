//! The tray icon: transfers go on with the window closed. Where the desktop
//! has no tray (some Wayland sessions), the window is the app: closing it
//! during a transfer minimizes it instead.

use tauri::menu::{Menu, MenuItem};
use tauri::tray::{MouseButton, MouseButtonState, TrayIconBuilder, TrayIconEvent};
use tauri::{AppHandle, Manager};

const TRAY_ID: &str = "main";

/// Builds the tray; false if this desktop has none.
pub fn build(app: &AppHandle) -> bool {
    let menu = (|| {
        let show = MenuItem::with_id(app, "show", "Show darkp2p", true, None::<&str>)?;
        let quit = MenuItem::with_id(app, "quit", "Quit", true, None::<&str>)?;
        Menu::with_items(app, &[&show, &quit])
    })();
    let Ok(menu) = menu else {
        return false;
    };
    let Some(icon) = app.default_window_icon().cloned() else {
        return false;
    };
    TrayIconBuilder::with_id(TRAY_ID)
        .icon(icon)
        .tooltip("darkp2p")
        .menu(&menu)
        .show_menu_on_left_click(false)
        .on_menu_event(|app, event| match event.id.as_ref() {
            "show" => show_window(app),
            "quit" => app.exit(0),
            _ => {}
        })
        .on_tray_icon_event(|tray, event| {
            if let TrayIconEvent::Click {
                button: MouseButton::Left,
                button_state: MouseButtonState::Up,
                ..
            } = event
            {
                show_window(tray.app_handle());
            }
        })
        .build(app)
        .is_ok()
}

pub fn show_window(app: &AppHandle) {
    if let Some(w) = app.get_webview_window("main") {
        let _ = w.unminimize();
        let _ = w.show();
        let _ = w.set_focus();
    }
}

/// The tooltip says a transfer runs, never which file.
pub fn set_busy(app: &AppHandle, busy: bool) {
    if let Some(tray) = app.tray_by_id(TRAY_ID) {
        let _ = tray.set_tooltip(Some(if busy {
            "darkp2p: transfer in progress"
        } else {
            "darkp2p"
        }));
    }
}
