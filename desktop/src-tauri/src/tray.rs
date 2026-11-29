mod panel;

use std::sync::atomic::{AtomicBool, Ordering};

use tauri::async_runtime::spawn_blocking;
use tauri::menu::{Menu, MenuItem};
use tauri::tray::{MouseButton, MouseButtonState, TrayIconBuilder, TrayIconEvent};
use tauri::{
    AppHandle, Manager, PhysicalPosition, RunEvent, WebviewWindow, WebviewWindowBuilder,
    WindowEvent,
};

const TRAY_ID: &str = "unfalter";
static DASHBOARD_OPENING: AtomicBool = AtomicBool::new(false);

pub fn install(app: &AppHandle) -> tauri::Result<()> {
    let dashboard = MenuItem::with_id(app, "tray-dashboard", "Open dashboard", true, None::<&str>)?;
    let quit = MenuItem::with_id(app, "tray-quit", "Quit Unfalter", true, None::<&str>)?;
    let menu = Menu::with_items(app, &[&dashboard, &quit])?;
    let mut tray = TrayIconBuilder::with_id(TRAY_ID)
        .tooltip("Unfalter · System monitor")
        .menu(&menu)
        .show_menu_on_left_click(false)
        .on_menu_event(|app, event| match event.id.as_ref() {
            "tray-dashboard" => show_dashboard(app),
            "tray-quit" => app.exit(0),
            _ => {}
        })
        .on_tray_icon_event(|tray, event| {
            if let TrayIconEvent::Click {
                position,
                button: MouseButton::Left,
                button_state: MouseButtonState::Up,
                ..
            } = event
                && let Err(error) = panel::toggle(tray.app_handle(), position)
            {
                eprintln!("Could not toggle the Unfalter monitor: {error}");
            }
        });
    if let Some(image) = app.default_window_icon() {
        tray = tray.icon(image.clone());
    }
    tray.build(app)?;
    Ok(())
}

pub fn handle_run_event(app: &AppHandle, event: RunEvent) {
    match event {
        RunEvent::ExitRequested {
            code: None, api, ..
        } if app.tray_by_id(TRAY_ID).is_some() => {
            api.prevent_exit();
        }
        RunEvent::Exit => {
            panel::dismiss();
        }
        RunEvent::WindowEvent {
            label,
            event: WindowEvent::Destroyed,
            ..
        } if label == "main" => {
            app.state::<crate::slowdown::CaptureState>().cancel_active();
        }
        _ => {}
    }
}

pub fn show_dashboard(app: &AppHandle) {
    panel::dismiss();
    if DASHBOARD_OPENING.swap(true, Ordering::AcqRel) {
        return;
    }
    let app = app.clone();
    // Creating a Windows WebView must run outside the tray/menu callback.
    spawn_blocking(move || {
        let outcome = dashboard_window(&app);
        DASHBOARD_OPENING.store(false, Ordering::Release);
        if let Err(error) = outcome {
            eprintln!("Could not open the Unfalter dashboard: {error}");
        }
    });
}

fn dashboard_window(app: &AppHandle) -> tauri::Result<()> {
    let dashboard = match app.get_webview_window("main") {
        Some(window) => window,
        None => {
            let config = app
                .config()
                .app
                .windows
                .iter()
                .find(|window| window.label == "main")
                .ok_or(tauri::Error::WindowNotFound)?;
            let window = WebviewWindowBuilder::from_config(app, config)?.build()?;
            if let Ok(handle) = window.hwnd() {
                crate::set_caption_colors(handle.0);
            }
            window
        }
    };
    dashboard.show()?;
    dashboard.unminimize()?;
    dashboard.set_focus()
}

#[tauri::command]
pub fn open_system_monitor(window: WebviewWindow) -> Result<(), &'static str> {
    let anchor = window.current_monitor().ok().flatten().map(|monitor| {
        let work = monitor.work_area();
        PhysicalPosition::new(
            f64::from(work.position.x) + f64::from(work.size.width) - 1.0,
            f64::from(work.position.y) + f64::from(work.size.height) - 1.0,
        )
    });
    let anchor = anchor
        .or_else(|| window.cursor_position().ok())
        .ok_or("The display position is unavailable.")?;
    panel::toggle(window.app_handle(), anchor).map_err(|_| "The system monitor could not open.")
}
