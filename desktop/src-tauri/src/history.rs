use std::sync::Arc;

use tauri::{Manager, WebviewWindow, async_runtime::spawn_blocking};
use unfalter_cli::dashboard::DashboardSnapshot;
use unfalter_cli::desktop_history::{self, SnapshotComparison, SnapshotHistory};

use crate::CurrentSnapshot;

#[tauri::command]
pub async fn read_snapshot_history(
    sampled_at_utc: Option<String>,
) -> Result<SnapshotHistory, &'static str> {
    spawn_blocking(move || desktop_history::read(sampled_at_utc.as_deref()))
        .await
        .map_err(|_| "Local history could not be read.")?
}

#[tauri::command]
pub async fn save_snapshot(
    window: WebviewWindow,
    sampled_at_utc: String,
) -> Result<(), &'static str> {
    spawn_blocking(move || {
        let snapshot = displayed_snapshot(&window, &sampled_at_utc)?;
        desktop_history::save(&snapshot.check)
    })
    .await
    .map_err(|_| "The snapshot could not be saved.")?
}

#[tauri::command]
pub async fn compare_snapshot(
    window: WebviewWindow,
    sampled_at_utc: String,
    earlier_run_id: String,
) -> Result<SnapshotComparison, &'static str> {
    spawn_blocking(move || {
        let snapshot = displayed_snapshot(&window, &sampled_at_utc)?;
        desktop_history::compare(&snapshot.check, &earlier_run_id)
    })
    .await
    .map_err(|_| "The comparison could not finish.")?
}

fn displayed_snapshot(
    window: &WebviewWindow,
    sampled_at_utc: &str,
) -> Result<Arc<DashboardSnapshot>, &'static str> {
    window
        .state::<CurrentSnapshot>()
        .0
        .lock()
        .map_err(|_| "Reopen Unfalter to read the current scan.")?
        .as_ref()
        .filter(|snapshot| snapshot.check.sampled_at_utc() == sampled_at_utc)
        .cloned()
        .ok_or("Refresh Machine Check and try again.")
}
