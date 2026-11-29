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
    "open_system_monitor",
];

fn main() -> Result<(), Box<dyn std::error::Error>> {
    println!("cargo:rerun-if-changed=monitor.rc");
    tauri_build::try_build(
        tauri_build::Attributes::new()
            .windows_attributes(
                tauri_build::WindowsAttributes::new().append_rc_content(include_str!("monitor.rc")),
            )
            .app_manifest(tauri_build::AppManifest::new().commands(COMMANDS)),
    )?;
    Ok(())
}
