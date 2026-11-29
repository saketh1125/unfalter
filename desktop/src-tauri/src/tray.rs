use std::sync::{
    Mutex,
    atomic::{AtomicBool, Ordering},
};

use tauri::async_runtime::{spawn, spawn_blocking};
use tauri::menu::{Menu, MenuItem};
use tauri::tray::{MouseButton, MouseButtonState, TrayIconBuilder, TrayIconEvent};
use tauri::{
    AppHandle, Emitter, Manager, PhysicalPosition, PhysicalSize, Theme, WebviewUrl, WebviewWindow,
    WebviewWindowBuilder, WindowEvent,
};
use unfalter_cli::dashboard::DashboardSnapshot;
use unfalter_cli::dashboard::quick_view::{QuickActivity, sample_activity};

use crate::CurrentSnapshot;

const PANEL: &str = "tray-panel";
const PANEL_WIDTH: f64 = 400.0;
const PANEL_HEIGHT: f64 = 500.0;
static OPENING: AtomicBool = AtomicBool::new(false);

pub fn install(app: &AppHandle, main: &WebviewWindow) -> tauri::Result<()> {
    let dashboard = MenuItem::with_id(app, "tray-dashboard", "Open dashboard", true, None::<&str>)?;
    let quit = MenuItem::with_id(app, "tray-quit", "Quit Unfalter", true, None::<&str>)?;
    let menu = Menu::with_items(app, &[&dashboard, &quit])?;
    let mut icon = TrayIconBuilder::with_id("unfalter")
        .tooltip("Unfalter · System monitor")
        .menu(&menu)
        .show_menu_on_left_click(false)
        .on_menu_event(|app, event| match event.id.as_ref() {
            "tray-dashboard" => {
                if let Err(error) = show_dashboard(app) {
                    eprintln!("Could not open the Unfalter dashboard: {error}");
                }
            }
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
            {
                let app = tray.app_handle().clone();
                spawn(async move {
                    let _ = toggle_panel(app, position).await;
                });
            }
        });
    if let Some(image) = app.default_window_icon() {
        icon = icon.icon(image.clone());
    }
    icon.build(app)?;

    let main_window = main.clone();
    main.on_window_event(move |event| {
        if let WindowEvent::CloseRequested { api, .. } = event
            && main_window.hide().is_ok()
        {
            api.prevent_close();
            let _ = main_window.emit_to("main", "dashboard-hidden", ());
        }
    });
    Ok(())
}

async fn toggle_panel(app: AppHandle, position: PhysicalPosition<f64>) -> Result<(), &'static str> {
    if OPENING.swap(true, Ordering::AcqRel) {
        return Ok(());
    }
    // Constructing a new WebView inside the Windows tray callback can deadlock.
    let result = spawn_blocking(move || match app.get_webview_window(PANEL) {
        Some(panel) => panel.close(),
        None => open_panel(&app, position),
    })
    .await;
    OPENING.store(false, Ordering::Release);
    result.and_then(|result| result).map_err(|error| {
        eprintln!("Could not toggle the Unfalter system panel: {error}");
        "The system monitor could not open or close."
    })
}

#[tauri::command]
pub async fn open_system_monitor(window: WebviewWindow) -> Result<(), &'static str> {
    let monitor = window.current_monitor().ok().flatten();
    let anchor = monitor.map(|monitor| {
        let work = monitor.work_area();
        PhysicalPosition::new(
            f64::from(work.position.x) + f64::from(work.size.width) - 1.0,
            f64::from(work.position.y) + f64::from(work.size.height) - 1.0,
        )
    });
    let anchor = anchor
        .or_else(|| window.cursor_position().ok())
        .ok_or("The display position is unavailable.")?;
    toggle_panel(window.app_handle().clone(), anchor).await
}

fn open_panel(app: &AppHandle, position: PhysicalPosition<f64>) -> tauri::Result<()> {
    let panel = WebviewWindowBuilder::new(app, PANEL, WebviewUrl::default())
        .title("Unfalter system monitor")
        .inner_size(PANEL_WIDTH, PANEL_HEIGHT)
        .visible(false)
        .decorations(false)
        .resizable(false)
        .skip_taskbar(true)
        .always_on_top(true)
        .theme(Some(Theme::Dark))
        .build()?;
    let result = place_panel(&panel, position).and_then(|()| panel.show());
    if result.is_err() {
        let _ = panel.close();
    } else {
        let _ = panel.set_focus();
    }
    result
}

fn place_panel(panel: &WebviewWindow, cursor: PhysicalPosition<f64>) -> tauri::Result<()> {
    let monitor = panel
        .monitor_from_point(cursor.x, cursor.y)?
        .or_else(|| panel.primary_monitor().ok().flatten());
    let Some(monitor) = monitor else {
        return panel.center();
    };
    let work = monitor.work_area();
    let scale = monitor.scale_factor();
    let margin = (8.0 * scale).round() as i32;
    let width = ((PANEL_WIDTH * scale).round() as i32).min(work.size.width as i32 - margin * 2);
    let height = ((PANEL_HEIGHT * scale).round() as i32).min(work.size.height as i32 - margin * 2);
    if width <= 0 || height <= 0 {
        return panel.center();
    }
    let left = work.position.x + margin;
    let top = work.position.y + margin;
    let right = work.position.x + work.size.width as i32 - margin;
    let bottom = work.position.y + work.size.height as i32 - margin;
    let x = (cursor.x.round() as i32 - width + margin).clamp(left, right - width);
    let y = (cursor.y.round() as i32 - height - margin).clamp(top, bottom - height);
    panel.set_position(PhysicalPosition::new(x, y))?;
    panel.set_size(PhysicalSize::new(width as u32, height as u32))
}

pub fn show_dashboard(app: &AppHandle) -> tauri::Result<()> {
    if let Some(dashboard) = app.get_webview_window("main") {
        dashboard.show()?;
        dashboard.unminimize()?;
        dashboard.set_focus()?;
    }
    if let Some(panel) = app.get_webview_window(PANEL) {
        panel.close()?;
    }
    Ok(())
}

#[tauri::command]
pub async fn read_tray_snapshot(window: WebviewWindow) -> Result<DashboardSnapshot, &'static str> {
    spawn_blocking(move || {
        let snapshot = window.state::<CurrentSnapshot>();
        let _guard = snapshot
            .0
            .lock()
            .map_err(|_| "The system scan is unavailable.")?;
        DashboardSnapshot::run().map_err(|_| "The system scan is unavailable.")
    })
    .await
    .map_err(|_| "The system scan did not finish.")?
}

#[tauri::command]
pub async fn read_tray_activity() -> Result<QuickActivity, &'static str> {
    static SAMPLE: Mutex<()> = Mutex::new(());
    spawn_blocking(|| {
        let _guard = SAMPLE
            .try_lock()
            .map_err(|_| "An activity sample is already running.")?;
        Ok(sample_activity())
    })
    .await
    .map_err(|_| "The live readings did not finish.")?
}

#[tauri::command]
pub fn open_tray_dashboard(window: WebviewWindow) -> Result<(), &'static str> {
    show_dashboard(window.app_handle()).map_err(|_| "The dashboard could not open.")
}

#[tauri::command]
pub fn dismiss_tray_panel(window: WebviewWindow) -> Result<(), &'static str> {
    window
        .close()
        .map_err(|_| "The system panel could not close.")
}
