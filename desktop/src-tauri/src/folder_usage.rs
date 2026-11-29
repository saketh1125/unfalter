use std::path::PathBuf;
use std::sync::Mutex;

use tauri::{Manager, WebviewWindow, async_runtime::spawn_blocking};
use tauri_plugin_dialog::DialogExt;
use unfalter_cli::dashboard::cleanup::folder_usage::{
    FolderUsage, FolderUsageScan, scan_folder_usage,
};

#[derive(Default)]
pub(super) struct FolderHistory(Mutex<Option<(PathBuf, FolderUsageScan)>>);

#[tauri::command]
pub(super) async fn read_folder_usage(
    window: WebviewWindow,
    pick_folder: bool,
) -> Result<Option<FolderUsage>, &'static str> {
    spawn_blocking(move || {
        let state = window.state::<FolderHistory>();
        let mut current = state
            .0
            .try_lock()
            .map_err(|_| "A folder scan is already running.")?;
        let folder = if pick_folder {
            let Some(path) = window
                .dialog()
                .file()
                .set_parent(&window)
                .set_title("Choose a folder to analyze")
                .blocking_pick_folder()
            else {
                return Ok(None);
            };
            path.into_path().map_err(|_| "Choose a local folder.")?
        } else {
            current
                .as_ref()
                .map(|(path, _)| path.clone())
                .ok_or("Choose a folder first.")?
        };
        let scan = scan_folder_usage(&folder)
            .map_err(|_| "Unfalter could not read that local folder with this account.")?;
        let previous = current
            .as_ref()
            .filter(|(path, _)| *path == folder)
            .map(|(_, scan)| scan);
        let report = scan.report(&folder, previous);
        *current = Some((folder, scan));
        Ok(Some(report))
    })
    .await
    .map_err(|_| "The folder scan did not finish.")?
}
