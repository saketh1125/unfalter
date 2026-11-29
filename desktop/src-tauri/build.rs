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
];

fn main() -> Result<(), Box<dyn std::error::Error>> {
    tauri_build::try_build(
        tauri_build::Attributes::new()
            .app_manifest(tauri_build::AppManifest::new().commands(COMMANDS)),
    )?;
    Ok(())
}
