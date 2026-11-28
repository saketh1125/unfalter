#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

use std::io;
use std::sync::{Arc, Mutex, TryLockError};

use tauri::{Manager, WebviewWindow, async_runtime::spawn_blocking};
use tauri_plugin_dialog::DialogExt;
use unfalter_cli::MachineCheck;

#[derive(Default)]
struct CurrentCheck(Mutex<Option<Arc<MachineCheck>>>);

#[tauri::command]
async fn run_machine_check(window: WebviewWindow) -> Result<Arc<MachineCheck>, &'static str> {
    spawn_blocking(move || {
        let state = window.state::<CurrentCheck>();
        let mut current = match state.0.try_lock() {
            Ok(current) => current,
            Err(TryLockError::WouldBlock) => return Err("Machine Check is already running."),
            Err(TryLockError::Poisoned(_)) => return Err("Reopen Unfalter to run another check."),
        };
        let sample = Arc::new(MachineCheck::run().map_err(|_| "Machine Check could not start.")?);
        *current = Some(Arc::clone(&sample));
        Ok(sample)
    })
    .await
    .map_err(|_| "Machine Check could not finish.")?
}

#[tauri::command]
async fn save_machine_check(
    window: WebviewWindow,
    sampled_at_utc: String,
) -> Result<bool, &'static str> {
    spawn_blocking(move || {
        let state = window.state::<CurrentCheck>();
        let sample = state
            .0
            .lock()
            .map_err(|_| "Reopen Unfalter to save a report.")?
            .as_ref()
            .filter(|sample| sample.sampled_at_utc() == sampled_at_utc)
            .cloned()
            .ok_or("Run Machine Check again before saving a report.")?;
        let Some(path) = window
            .dialog()
            .file()
            .set_parent(&window)
            .set_title("Save Machine Check report")
            .set_file_name("unfalter-machine-check.html")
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

fn main() -> tauri::Result<()> {
    tauri::Builder::default()
        .manage(CurrentCheck::default())
        .plugin(tauri_plugin_dialog::init())
        .invoke_handler(tauri::generate_handler![
            run_machine_check,
            save_machine_check
        ])
        .run(tauri::generate_context!())
}
