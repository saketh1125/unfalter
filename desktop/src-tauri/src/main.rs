#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod actions;
mod battery;
mod cleanup_advice;
mod folder_usage;
mod history;
mod slowdown;
mod startup_recovery;
#[cfg(windows)]
mod tray;

use std::io;
use std::sync::{Arc, Mutex, TryLockError};

use tauri::{Manager, WebviewWindow, async_runtime::spawn_blocking};
use tauri_plugin_dialog::DialogExt;
use unfalter_cli::dashboard::startup::{self, StartupSnapshot};
use unfalter_cli::dashboard::{DashboardSnapshot, Observation, open_drive_utility, sample_memory};

#[derive(Default)]
struct CurrentSnapshot(Mutex<Option<Arc<DashboardSnapshot>>>);

#[tauri::command]
async fn refresh_dashboard(window: WebviewWindow) -> Result<Arc<DashboardSnapshot>, &'static str> {
    spawn_blocking(move || {
        let state = window.state::<CurrentSnapshot>();
        let mut current = match state.0.try_lock() {
            Ok(current) => current,
            Err(TryLockError::WouldBlock) => return Err("Machine Check is already running."),
            Err(TryLockError::Poisoned(_)) => return Err("Reopen Unfalter to run another check."),
        };
        let sample =
            Arc::new(DashboardSnapshot::run().map_err(|_| "The dashboard could not refresh.")?);
        *current = Some(Arc::clone(&sample));
        Ok(sample)
    })
    .await
    .map_err(|_| "Machine Check could not finish.")?
}

#[tauri::command]
async fn save_dashboard(
    window: WebviewWindow,
    sampled_at_utc: String,
) -> Result<bool, &'static str> {
    spawn_blocking(move || {
        let state = window.state::<CurrentSnapshot>();
        let sample = state
            .0
            .lock()
            .map_err(|_| "Reopen Unfalter to save a report.")?
            .as_ref()
            .filter(|sample| sample.check.sampled_at_utc() == sampled_at_utc)
            .cloned()
            .ok_or("Run Machine Check again before saving a report.")?;
        let Some(path) = window
            .dialog()
            .file()
            .set_parent(&window)
            .set_title("Save Unfalter system report")
            .set_file_name("unfalter-system-report.html")
            .add_filter("HTML report", &["html"])
            .blocking_save_file()
        else {
            return Ok(false);
        };
        let mut path = path
            .into_path()
            .map_err(|_| "Choose a local file for the report.")?;
        if path.extension().is_none() {
            path.set_extension("html");
        }
        sample
            .save_html(&path)
            .map_err(|error| match error.kind() {
                io::ErrorKind::AlreadyExists => "That file already exists. Choose another name.",
                io::ErrorKind::PermissionDenied => {
                    "Unfalter cannot write there. Choose another folder."
                }
                _ => "The report could not be saved.",
            })?;
        Ok(true)
    })
    .await
    .map_err(|_| "The report could not be saved.")?
}

#[tauri::command]
async fn read_memory() -> Result<Observation, &'static str> {
    spawn_blocking(|| sample_memory().map_err(|_| "The memory reading is unavailable."))
        .await
        .map_err(|_| "The memory reading did not finish.")?
}

#[cfg(target_os = "linux")]
#[tauri::command]
async fn read_linux_health()
-> Result<unfalter_cli::dashboard::linux_health::LinuxHealth, &'static str> {
    spawn_blocking(unfalter_cli::dashboard::linux_health::sample_linux_health)
        .await
        .map_err(|_| "The Linux system health check did not finish.")
}

#[tauri::command]
async fn open_storage_utility() -> Result<(), &'static str> {
    spawn_blocking(|| open_drive_utility().map_err(|_| "The system drive utility could not open."))
        .await
        .map_err(|_| "The system drive utility could not open.")?
}

#[tauri::command]
async fn read_startup() -> Result<StartupSnapshot, &'static str> {
    static SCAN: Mutex<()> = Mutex::new(());
    spawn_blocking(|| {
        let _scan = SCAN
            .try_lock()
            .map_err(|_| "A startup scan is already running.")?;
        startup::read_startup().map_err(|_| "Unfalter could not read startup sources.")
    })
    .await
    .map_err(|_| "The startup scan did not finish.")?
}

#[tauri::command]
async fn open_startup_settings() -> Result<(), &'static str> {
    spawn_blocking(|| {
        startup::open_startup_settings().map_err(|error| match error.kind() {
            io::ErrorKind::Unsupported => "Windows Startup Apps is unavailable on this platform.",
            _ => "Windows Startup Apps could not open.",
        })
    })
    .await
    .map_err(|_| "Windows Startup Apps could not open.")?
}

fn main() -> tauri::Result<()> {
    let app = tauri::Builder::default();
    #[cfg(all(windows, not(feature = "recovery-lab")))]
    let app = app.plugin(tauri_plugin_single_instance::init(|app, _, _| {
        tray::show_dashboard(app);
    }));
    #[cfg(windows)]
    let app = app.setup(|app| {
        if let Some(window) = app.get_webview_window("main")
            && let Ok(handle) = window.hwnd()
        {
            set_caption_colors(handle.0);
        }
        if let Err(error) = tray::install(app.handle()) {
            eprintln!("Unfalter could not create its notification-area icon: {error}");
        }
        Ok(())
    });
    app.manage(CurrentSnapshot::default())
        .manage(actions::CleanupState::default())
        .manage(folder_usage::FolderHistory::default())
        .manage(actions::ProcessAction::default())
        .manage(slowdown::CaptureState::default())
        .plugin(tauri_plugin_dialog::init())
        .invoke_handler(tauri::generate_handler![
            refresh_dashboard,
            save_dashboard,
            read_memory,
            #[cfg(target_os = "linux")]
            read_linux_health,
            open_storage_utility,
            actions::scan_storage_cleanup,
            actions::clean_storage,
            cleanup_advice::analyze_cleanup,
            folder_usage::read_folder_usage,
            history::read_snapshot_history,
            history::save_snapshot,
            history::compare_snapshot,
            battery::sample_battery_power,
            battery::save_sleepstudy_report,
            actions::read_processes,
            actions::end_process,
            read_startup,
            open_startup_settings,
            slowdown::start_slowdown,
            slowdown::cancel_slowdown,
            startup_recovery::read_startup_recovery,
            startup_recovery::disable_startup_entry,
            startup_recovery::undo_startup_entry,
            startup_recovery::reconcile_startup_entry,
            #[cfg(windows)]
            tray::open_system_monitor
        ])
        .build(tauri::generate_context!())?
        .run(|_app, _event| {
            #[cfg(windows)]
            tray::handle_run_event(_app, _event);
        });
    Ok(())
}

#[cfg(windows)]
fn set_caption_colors(handle: windows_sys::Win32::Foundation::HWND) {
    use windows_sys::Win32::Graphics::Dwm::{
        DWMWA_BORDER_COLOR, DWMWA_CAPTION_COLOR, DWMWA_TEXT_COLOR, DwmSetWindowAttribute,
    };

    for (attribute, color) in [
        (DWMWA_CAPTION_COLOR, 0x0018_1818u32),
        (DWMWA_BORDER_COLOR, 0x0030_3030),
        (DWMWA_TEXT_COLOR, 0x00f1_f1f1),
    ] {
        // SAFETY: the window is live and each color attribute points to one COLORREF.
        unsafe {
            DwmSetWindowAttribute(
                handle,
                attribute as u32,
                std::ptr::from_ref(&color).cast(),
                size_of::<u32>() as u32,
            );
        }
    }
}
