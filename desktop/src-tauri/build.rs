const COMMANDS: &[&str] = &[
    "refresh_dashboard",
    "save_dashboard",
    "read_memory",
    "open_storage_utility",
    "scan_storage_cleanup",
    "clean_storage",
    "read_processes",
    "end_process",
    "read_startup",
    "open_startup_settings",
    "start_slowdown",
    "cancel_slowdown",
    "read_startup_recovery",
    "disable_startup_entry",
    "undo_startup_entry",
    "reconcile_startup_entry",
    "read_tray_snapshot",
    "read_tray_activity",
    "open_tray_dashboard",
    "dismiss_tray_panel",
    "open_system_monitor",
];

fn main() -> Result<(), Box<dyn std::error::Error>> {
    tauri_build::try_build(
        tauri_build::Attributes::new()
            .app_manifest(tauri_build::AppManifest::new().commands(COMMANDS)),
    )?;
    Ok(())
}
